#!/usr/bin/env python3
"""HDB-20 (PAR-14) browser journeys for the pinned upstream React client.

Drives the same project journeys against the pinned oracle server and the
Rust candidate server with one headless Chromium, viewport, locale and
light theme, and records screenshots per work family plus step evidence.
The REST captures of HDB-16 link to these journeys but do not replace them
(AC7): keyboard/focus, drag-and-drop, unsaved navigation, concurrency
feedback and layout states are observed in the browser itself.

Workspace navigation (PAR-17) and maintenance journeys (PAR-21) are out of
scope: in this cut the oracle already implements GET /api/tasks/duplicates
(200) and POST /api/tasks/cleanup/execute (400 on validation), while the
candidate answers 501 on both (pending PAR-21, as declared in the README,
the receipt and the NOTICE); the client records that error without
breaking the journeys.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))

from hdb16_fixture import RECORDED_FIXTURE_MTIME_ISO, copy_fixture  # noqa: E402

FIXTURE = REPO_ROOT / "compat" / "fixtures" / "hdb16-populated"
EMPTY_FIXTURE = REPO_ROOT / "compat" / "fixtures" / "minimal-project"
DEFAULT_ORACLE = Path(
    "/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/"
    "oracle-bin/backlog-oracle-236629be"
)
VIEWPORT = {"width": 1440, "height": 1000}

LIMITATIONS = [
    "Solo se recorren los flujos de proyecto del inventario (PAR-14); la navegacion workspace multiproyecto es PAR-17 y no se simula como terminada.",
    "Los recorridos de mantenimiento (duplicados, reparacion y cleanup) son PAR-21; sus endpoints responden 501 y el cliente muestra el error sin romper el resto.",
    "Un unico Chromium headless de Playwright, viewport 1440x1000 y tema claro fijado por localStorage; no se acredita otro navegador ni el tema oscuro mas alla del toggle registrado en settings.",
    "Las capturas comparan oracle y candidato con el mismo fixture, mtimes estampados, viewport, tema y fuentes Geist empaquetadas; las diferencias de pixeles se clasifican por umbral declarado en el recibo.",
    "El estado de carga se aisla reteniendo en el driver las respuestas API de datos (/api/search y /api/task/) y se verifica por aserciones DOM ([role=status][aria-label='Loading tasks'], aria-busy del detalle) en ambos servidores; las capturas loading-* se conservan con su sha256 en el paso pero no entran en la comparacion de pixeles porque dependen de la fase de la animacion pulse.",
]


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def wait_ready(address: str, timeout: float = 30.0) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(address + "/api/status", timeout=1) as response:
                if response.status == 200:
                    return True
        except Exception:
            time.sleep(0.1)
    return False


def api_request(address: str, method: str, path: str, payload: Any = None) -> tuple[int, Any]:
    data = json.dumps(payload).encode() if payload is not None else None
    request = urllib.request.Request(
        address + path,
        data=data,
        method=method,
        headers={"Content-Type": "application/json"} if data else {},
    )
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return response.status, json.loads(response.read().decode("utf-8"))
    except urllib.error.HTTPError as error:
        raw = error.read().decode("utf-8", "replace")
        try:
            return error.code, json.loads(raw)
        except Exception:
            return error.code, {"raw": raw[:500]}


class Server:
    def __init__(self, name: str, binary: Path, fixture: Path, temp_root: Path):
        self.name = name
        self.project = temp_root / f"project-{name}"
        copy_fixture(fixture, self.project)
        self.port = free_port()
        self.address = f"http://127.0.0.1:{self.port}"
        args = [str(binary), "browser", "--port", str(self.port), "--host", "127.0.0.1"]
        if name.startswith("oracle"):
            args += ["--no-open", "--non-interactive"]
        self.log_path = temp_root / f"server-{name}.log"
        self.process = subprocess.Popen(
            args,
            cwd=self.project,
            stdout=self.log_path.open("wb"),
            stderr=subprocess.STDOUT,
        )

    def ready(self) -> bool:
        return wait_ready(self.address)

    def stop(self) -> None:
        import signal

        self.process.send_signal(signal.SIGINT)
        try:
            self.process.wait(timeout=5)
        except Exception:
            self.process.kill()


def settle(page: Any, seconds: float = 0.6) -> None:
    try:
        page.wait_for_load_state("networkidle", timeout=8000)
    except Exception:
        pass
    time.sleep(seconds)


def active_element(page: Any) -> dict[str, Any]:
    return page.evaluate(
        """() => {
          const el = document.activeElement;
          if (!el) return {tag: null};
          return {
            tag: el.tagName,
            ariaLabel: el.getAttribute('aria-label'),
            placeholder: el.getAttribute('placeholder'),
            text: (el.textContent || '').trim().slice(0, 80),
          };
        }"""
    )


def shot(page: Any, directory: Path, name: str) -> dict[str, Any]:
    path = directory / f"{name}.png"
    page.screenshot(path=str(path))
    data = path.read_bytes()
    return {"path": path.name, "bytes": len(data), "sha256": sha256_bytes(data)}


def run_journeys(server: Server, browser: Any, shots_dir: Path) -> dict[str, Any]:
    context = browser.new_context(
        viewport=VIEWPORT, color_scheme="light", locale="en-US"
    )
    context.add_init_script(
        "try { localStorage.setItem('backlog-theme', 'light'); } catch (e) {}"
    )
    page = context.new_page()
    steps: list[dict[str, Any]] = []
    dialogs: list[dict[str, Any]] = []
    dialog_action: dict[str, str] = {"next": "dismiss"}
    external: list[str] = []
    console_errors: list[str] = []
    failed: list[dict[str, Any]] = []
    request_urls: list[str] = []

    def on_dialog(dialog: Any) -> None:
        action = dialog_action["next"]
        dialog_action["next"] = "dismiss"
        dialogs.append({"message": dialog.message, "action": action})
        if action == "accept":
            dialog.accept()
        else:
            dialog.dismiss()

    page.on("dialog", on_dialog)
    page.on("console", lambda m: console_errors.append(m.text[:200]) if m.type == "error" else None)
    page.on("request", lambda r: request_urls.append(r.url))
    page.on(
        "response",
        lambda r: failed.append(
            {"status": r.status, "method": r.request.method, "url": r.url.replace(server.address, "")}
        )
        if r.status >= 400
        else None,
    )

    def record(name: str, passed: bool, detail: dict[str, Any] | None = None, error: str | None = None) -> None:
        entry: dict[str, Any] = {"name": name, "status": "PASS" if passed else "FAIL"}
        if detail:
            entry.update(detail)
        if error:
            entry["error"] = error
        steps.append(entry)

    def step(name: str, fn: Callable[[], dict[str, Any]]) -> None:
        try:
            detail = fn() or {}
            record(name, detail.pop("_passed", True), detail)
        except Exception as error:  # noqa: BLE001 - recorded as journey failure
            record(name, False, {}, f"{type(error).__name__}: {error}"[:400])

    address = server.address
    shots: dict[str, Any] = {}

    def goto(path: str) -> None:
        page.goto(address + path, wait_until="load", timeout=30000)
        settle(page)

    # --- list + search keyboard journey -------------------------------------
    def j_list() -> dict[str, Any]:
        goto("/tasks")
        page.wait_for_selector("text=Alpha", timeout=20000)
        body = page.inner_text("body")
        shots["list"] = shot(page, shots_dir, "list")
        return {
            "_passed": "Alpha" in body and "Beta" in body,
            "url": page.url.replace(address, ""),
            "has_alpha_beta_gamma": all(t in body for t in ("Alpha", "Beta", "Gamma")),
            "gamma_in_collapsed_done_group": "Gamma" in body,
        }

    def j_search() -> dict[str, Any]:
        page.keyboard.press("Control+k")
        page.wait_for_selector("input[placeholder*='Search' i], [role='combobox']", timeout=10000)
        focused = active_element(page)
        page.keyboard.type("Alpha")
        page.wait_for_selector("text=Alpha", timeout=10000)
        time.sleep(0.5)
        shots["search-dialog"] = shot(page, shots_dir, "search-dialog")
        body = page.inner_text("body")
        page.keyboard.press("Escape")
        time.sleep(0.4)
        closed = "Alpha results" not in page.inner_text("body") or page.url.replace(address, "").startswith("/tasks")
        return {
            "_passed": focused.get("tag") in ("INPUT", "TEXTAREA") and "Alpha" in body,
            "focus_after_open": focused,
            "dialog_closed_on_escape": closed,
        }

    step("list_load", j_list)
    step("search_keyboard", j_search)

    # --- task panel, criteria edit, unsaved guard, concurrency --------------
    def j_panel_open() -> dict[str, Any]:
        goto("/tasks")
        page.wait_for_selector("text=Alpha", timeout=20000)
        page.get_by_text("Alpha", exact=True).first.click()
        page.wait_for_selector("text=Sessions expire", timeout=20000)
        settle(page)
        shots["task-panel"] = shot(page, shots_dir, "task-panel")
        return {
            "_passed": "task=TASK-1" in page.url or "/tasks/TASK-1" in page.url,
            "url": page.url.replace(address, ""),
            "focus": active_element(page),
        }

    def j_edit_ac() -> dict[str, Any]:
        page.locator("button", has_text="Edit").first.click()
        page.wait_for_selector("input[aria-label='Title']", timeout=15000)
        box = page.locator(
            "xpath=//li[contains(., 'Sessions expire')]//input[@type='checkbox']"
        ).first.element_handle(timeout=15000)
        page.evaluate("(cb) => cb.click()", box)
        time.sleep(0.4)
        page.keyboard.press("Control+s")
        time.sleep(1.2)
        settle(page)
        _, task = api_request(address, "GET", "/api/tasks/TASK-1")
        detail = task.get("task") if isinstance(task.get("task"), dict) else task
        criteria = (
            detail.get("acceptanceCriteriaItems")
            or detail.get("acceptanceCriteria")
            or detail.get("acceptance_criteria_items")
            or []
        )
        checked = [bool(c.get("checked")) for c in criteria if isinstance(c, dict)]
        shots["task-panel-after-ac"] = shot(page, shots_dir, "task-panel-after-ac")
        return {"_passed": len(checked) >= 2 and checked[:2] == [True, True], "checked": checked}

    def j_unsaved_guard() -> dict[str, Any]:
        page.locator("button", has_text="Edit").first.click()
        page.wait_for_selector("input[aria-label='Title']", timeout=15000)
        title_input = page.locator("input[aria-label='Title']").first
        original = title_input.input_value()
        title_input.fill(original + " HDB20")
        time.sleep(0.3)
        dialog_action["next"] = "dismiss"
        page.locator("button[aria-label='Close task']").first.click()
        time.sleep(0.8)
        stayed = "TASK-1" in page.url
        dialog_action["next"] = "accept"
        page.locator("button[aria-label='Close task']").first.click()
        page.wait_for_selector("text=Beta", timeout=20000)
        settle(page)
        shots["list-after-discard"] = shot(page, shots_dir, "list-after-discard")
        _, task = api_request(address, "GET", "/api/tasks/TASK-1")
        return {
            "_passed": stayed and task.get("title") == original,
            "original_title": original,
            "stayed_after_dismiss": stayed,
            "title_after_accept": task.get("title"),
            "dialogs": list(dialogs),
        }

    def j_concurrency() -> dict[str, Any]:
        goto("/tasks/TASK-1/alpha")
        page.wait_for_selector("text=Alpha", timeout=20000)
        shots["task-page"] = shot(page, shots_dir, "task-page")
        page.locator("button", has_text="Edit").first.click()
        page.wait_for_selector("input[aria-label='Title']", timeout=15000)
        title_input = page.locator("input[aria-label='Title']").first
        mine = title_input.input_value() + " UI"
        title_input.fill(mine)
        _, current = api_request(address, "GET", "/api/tasks/TASK-1")
        payload = dict(current)
        payload["title"] = "Alpha external"
        status, _ = api_request(address, "PUT", "/api/tasks/TASK-1", payload)
        page.keyboard.press("Control+s")
        time.sleep(1.5)
        settle(page)
        body = page.inner_text("body")
        shots["task-page-conflict"] = shot(page, shots_dir, "task-page-conflict")
        low = body.lower()
        feedback = (
            "newer version of this task is available" in low
            or "409" in body
            or "conflict" in low
            or "failed" in low
        )
        return {
            "_passed": status == 200 and feedback,
            "external_put_status": status,
            "feedback_visible": feedback,
            "newer_version_notice": "newer version of this task is available" in low,
            "body_snippet": body[:600].replace("\n", " | "),
        }

    step("panel_open", j_panel_open)
    step("edit_acceptance_criterion", j_edit_ac)
    step("unsaved_changes_guard", j_unsaved_guard)
    step("concurrency_error_feedback", j_concurrency)

    # --- deeplink page close / back position --------------------------------
    def j_deeplink_close() -> dict[str, Any]:
        dialog_action["next"] = "accept"
        goto("/tasks/TASK-2/beta")
        page.wait_for_selector("text=Beta", timeout=20000)
        settle(page)
        before = page.url.replace(address, "")
        page.keyboard.press("Escape")
        time.sleep(0.8)
        settle(page)
        after = page.url.replace(address, "")
        return {
            "_passed": "TASK-2" in before and "TASK-2" not in after,
            "before": before,
            "after_escape": after,
            "focus": active_element(page),
        }

    def j_invalid_link() -> dict[str, Any]:
        goto("/tasks/TASK-999/nope")
        time.sleep(2.0)
        settle(page)
        body = page.inner_text("body")
        shots["invalid-task-link"] = shot(page, shots_dir, "invalid-task-link")
        low = body.lower()
        return {
            "_passed": "TASK-999" in body or "not a valid" in low or "not valid" in low,
            "url": page.url.replace(address, ""),
            "body_snippet": body[:600].replace("\n", " | "),
        }

    step("deeplink_page_escape_close", j_deeplink_close)
    step("invalid_task_link_notice", j_invalid_link)

    # --- board, selection and drag-and-drop ---------------------------------
    def j_board_dnd() -> dict[str, Any]:
        goto("/board")
        page.wait_for_selector("text=Alpha", timeout=20000)
        settle(page)
        shots["board"] = shot(page, shots_dir, "board")
        _, before_task = api_request(address, "GET", "/api/tasks/TASK-1")

        def drag(card_text: str, column_status: str) -> None:
            page.evaluate(
                """([cardText, status]) => {
                  const cards = [...document.querySelectorAll('*')];
                  const card = cards.find(el => el.draggable && el.textContent.includes(cardText));
                  const cols = [...document.querySelectorAll('*')];
                  const col = cols.find(el => el.getAttribute('data-status') === status)
                    || cols.find(el => el.textContent.trim().startsWith(status) && el.querySelector('[draggable=true], [draggable=\"true\"]'));
                  if (!card || !col) throw new Error('card or column not found');
                  const dt = new DataTransfer();
                  card.dispatchEvent(new DragEvent('dragstart', {bubbles: true, cancelable: true, dataTransfer: dt}));
                  col.dispatchEvent(new DragEvent('dragover', {bubbles: true, cancelable: true, dataTransfer: dt}));
                  col.dispatchEvent(new DragEvent('drop', {bubbles: true, cancelable: true, dataTransfer: dt}));
                  card.dispatchEvent(new DragEvent('dragend', {bubbles: true, cancelable: true, dataTransfer: dt}));
                }""",
                [card_text, column_status],
            )

        drag("Alpha", "In Progress")
        time.sleep(1.5)
        settle(page)
        _, after_task = api_request(address, "GET", "/api/tasks/TASK-1")
        shots["board-after-dnd"] = shot(page, shots_dir, "board-after-dnd")
        return {
            "_passed": before_task.get("status") == "To Do" and after_task.get("status") == "In Progress",
            "status_before": before_task.get("status"),
            "status_after": after_task.get("status"),
        }

    step("board_dnd_move", j_board_dnd)

    # --- records: documentation, decisions, milestones, drafts --------------
    def j_documentation() -> dict[str, Any]:
        goto("/documentation")
        page.wait_for_selector("text=Architecture", timeout=20000)
        shots["documentation"] = shot(page, shots_dir, "documentation")
        page.get_by_text("Architecture", exact=False).first.click()
        page.wait_for_selector("text=Architecture", timeout=20000)
        settle(page)
        shots["documentation-detail"] = shot(page, shots_dir, "documentation-detail")
        return {"_passed": "/documentation/" in page.url, "url": page.url.replace(address, "")}

    def j_decisions() -> dict[str, Any]:
        goto("/decisions")
        page.wait_for_selector("text=Adopt Fuse", timeout=20000)
        shots["decisions"] = shot(page, shots_dir, "decisions")
        page.get_by_text("Adopt Fuse", exact=False).first.click()
        page.wait_for_selector("text=Adopt Fuse", timeout=20000)
        settle(page)
        shots["decision-detail"] = shot(page, shots_dir, "decision-detail")
        return {"_passed": "/decisions/" in page.url, "url": page.url.replace(address, "")}

    def j_milestones() -> dict[str, Any]:
        goto("/milestones")
        page.wait_for_selector("text=Release", timeout=20000)
        shots["milestones"] = shot(page, shots_dir, "milestones")
        return {"_passed": "Release" in page.inner_text("body")}

    def j_drafts() -> dict[str, Any]:
        goto("/drafts")
        page.wait_for_selector("text=Idea", timeout=20000)
        shots["drafts"] = shot(page, shots_dir, "drafts")
        return {"_passed": "Idea" in page.inner_text("body")}

    def j_statistics() -> dict[str, Any]:
        goto("/statistics")
        page.wait_for_selector("text=Alpha", timeout=20000)
        shots["statistics"] = shot(page, shots_dir, "statistics")
        return {"_passed": "Alpha" in page.inner_text("body")}

    def j_settings() -> dict[str, Any]:
        goto("/settings")
        settle(page)
        shots["settings"] = shot(page, shots_dir, "settings")
        body = page.inner_text("body")
        dark_before = page.evaluate("document.documentElement.classList.contains('dark')")

        def click_theme_toggle() -> str:
            return page.evaluate(
                """() => {
                  const btn = [...document.querySelectorAll('button')].find(
                    b => (b.getAttribute('aria-label') || '').startsWith('Switch to'));
                  if (!btn) return 'missing';
                  const label = btn.getAttribute('aria-label');
                  btn.click();
                  return label;
                }"""
            )

        label1 = click_theme_toggle()
        time.sleep(0.5)
        dark_after = page.evaluate("document.documentElement.classList.contains('dark')")
        label2 = click_theme_toggle()
        time.sleep(0.5)
        dark_restored = page.evaluate("document.documentElement.classList.contains('dark')")
        return {
            "_passed": dark_before is False and dark_after is True and dark_restored is False,
            "dark_before": dark_before,
            "dark_after_toggle": dark_after,
            "dark_restored": dark_restored,
            "toggle_labels": [label1, label2],
            "body_snippet": body[:300].replace("\n", " | "),
        }

    step("documentation_pages", j_documentation)
    step("decisions_pages", j_decisions)
    step("milestones_page", j_milestones)
    step("drafts_page", j_drafts)
    step("statistics_page", j_statistics)
    step("settings_page_theme_toggle", j_settings)

    # --- questions on TASK-12, live external change, invalid -----------------
    def j_questions() -> dict[str, Any]:
        goto("/tasks?task=TASK-12")
        page.wait_for_selector("text=Which store?", timeout=20000)
        shots["task-questions"] = shot(page, shots_dir, "task-questions")
        body = page.inner_text("body")
        return {
            "_passed": "Which store?" in body and "Shared store." in body,
            "has_question_and_answer": "Which store?" in body and "Shared store." in body,
        }

    def j_live_external() -> dict[str, Any]:
        goto("/tasks")
        page.wait_for_selector("text=Beta", timeout=20000)
        _, current = api_request(address, "GET", "/api/tasks/TASK-2")
        payload = dict(current)
        payload["title"] = "Beta live"
        status, _ = api_request(address, "PUT", "/api/tasks/TASK-2", payload)
        page.wait_for_selector("text=Beta live", timeout=15000)
        return {"_passed": status == 200, "put_status": status}

    step("task_questions_visible", j_questions)
    step("live_external_change", j_live_external)

    # --- board multi-select, intra-column reorder, isolated loading ---------
    def api_tasks_by_status(status: str) -> list[dict[str, Any]]:
        _, data = api_request(address, "GET", "/api/tasks")
        tasks = data.get("tasks") if isinstance(data, dict) else data
        if not isinstance(tasks, list):
            return []
        selected = [t for t in tasks if isinstance(t, dict) and t.get("status") == status]
        return sorted(selected, key=lambda t: (t.get("ordinal") is None, t.get("ordinal") or 0))

    def j_board_multi_select() -> dict[str, Any]:
        goto("/board")
        page.wait_for_selector("text=Alpha", timeout=20000)
        settle(page)

        def ctrl_click_card(title: str) -> None:
            page.locator("[draggable='true']", has_text=title).first.click(modifiers=["Control"])
            time.sleep(0.6)

        def selected_count() -> int:
            return page.evaluate("document.querySelectorAll('[aria-selected=\"true\"]').length")

        ctrl_click_card("Delta")
        ctrl_click_card("Alpha")
        page.wait_for_selector('[role="toolbar"][aria-label="Task selection"]', timeout=10000)
        toolbar_text = page.locator('[role="toolbar"][aria-label="Task selection"]').first.inner_text()
        selected_before = selected_count()
        shots["board-multi-select"] = shot(page, shots_dir, "board-multi-select")
        page.keyboard.press("Escape")
        time.sleep(0.6)
        cleared_on_escape = (
            page.locator('[role="toolbar"][aria-label="Task selection"]').count() == 0
            and selected_count() == 0
        )
        ctrl_click_card("Alpha")
        ctrl_click_card("Delta")
        selected_again = selected_count()
        page.locator("#batch-move-status").select_option(label="In Progress")
        time.sleep(0.3)
        page.get_by_role("button", name="Move", exact=True).click()
        time.sleep(2.0)
        settle(page)
        _, task1 = api_request(address, "GET", "/api/tasks/TASK-1")
        _, task12 = api_request(address, "GET", "/api/tasks/TASK-12")
        return {
            "_passed": (
                "2 selected" in toolbar_text
                and selected_before == 2
                and cleared_on_escape
                and selected_again == 2
                and task1.get("status") == "In Progress"
                and task12.get("status") == "In Progress"
                and page.locator('[role="toolbar"][aria-label="Task selection"]').count() == 0
            ),
            "toolbar_text": toolbar_text.replace("\n", " | "),
            "selected_before_move": selected_before,
            "cleared_on_escape": cleared_on_escape,
            "selected_before_batch_move": selected_again,
            "task1_status_after": task1.get("status"),
            "task12_status_after": task12.get("status"),
            "task1_ordinal_after": task1.get("ordinal"),
            "task12_ordinal_after": task12.get("ordinal"),
        }

    def j_board_intra_reorder() -> dict[str, Any]:
        before = api_tasks_by_status("In Progress")
        before_ids = [t.get("id") for t in before]
        before_ordinals = {t.get("id"): t.get("ordinal") for t in before}
        page.evaluate(
            """([status]) => {
              const groups = [...document.querySelectorAll('div[role="group"]')];
              const group = groups.find(g => g.querySelector('h3') && g.querySelector('h3').textContent.trim() === status);
              if (!group) throw new Error('column not found');
              const card = group.querySelector('[draggable="true"]');
              if (!card) throw new Error('card not found');
              const dt = new DataTransfer();
              card.dispatchEvent(new DragEvent('dragstart', {bubbles: true, cancelable: true, dataTransfer: dt}));
              group.dispatchEvent(new DragEvent('dragover', {bubbles: true, cancelable: true, dataTransfer: dt}));
              group.dispatchEvent(new DragEvent('drop', {bubbles: true, cancelable: true, dataTransfer: dt}));
              card.dispatchEvent(new DragEvent('dragend', {bubbles: true, cancelable: true, dataTransfer: dt}));
            }""",
            ["In Progress"],
        )
        time.sleep(2.0)
        settle(page)
        after = api_tasks_by_status("In Progress")
        after_ids = [t.get("id") for t in after]
        after_ordinals = {t.get("id"): t.get("ordinal") for t in after}
        shots["board-after-intra-reorder"] = shot(page, shots_dir, "board-after-intra-reorder")
        moved_id = before_ids[0] if before_ids else None
        expected_ids = before_ids[1:] + before_ids[:1]
        return {
            "_passed": (
                len(before_ids) >= 2
                and after_ids == expected_ids
                and moved_id is not None
                and after_ordinals.get(moved_id) == max(after_ordinals.values())
                and (after_ordinals.get(moved_id) or 0) > (before_ordinals.get(moved_id) or 0)
            ),
            "column": "In Progress",
            "order_before": before_ids,
            "order_after": after_ids,
            "moved_task": moved_id,
            "ordinal_before": before_ordinals.get(moved_id),
            "ordinal_after": after_ordinals.get(moved_id),
        }

    def j_loading_states() -> dict[str, Any]:
        ctx2 = browser.new_context(viewport=VIEWPORT, color_scheme="light", locale="en-US")
        ctx2.add_init_script(
            "try { localStorage.setItem('backlog-theme', 'light'); } catch (e) {}"
        )
        p2 = ctx2.new_page()
        held: list[Any] = []
        holding = {"on": True}

        def handler(route: Any) -> None:
            url = route.request.url
            if holding["on"] and ("/api/search" in url or "/api/task/" in url):
                held.append(route)
                return
            route.continue_()

        def release() -> int:
            # Stop holding before releasing: the client retries the held
            # requests, and a retry must flow instead of being held again.
            holding["on"] = False
            count = len(held)
            for route in held:
                try:
                    route.continue_()
                except Exception:
                    pass
            held.clear()
            return count

        def poll(js: str, timeout: float = 20.0) -> Any:
            deadline = time.time() + timeout
            while time.time() < deadline:
                try:
                    value = p2.evaluate(js)
                except Exception:
                    value = None
                if value:
                    return value
                time.sleep(0.25)
            return None

        detail: dict[str, Any] = {}
        try:
            p2.route("**/api/**", handler)
            p2.goto(address + "/tasks", wait_until="commit", timeout=30000)
            found = poll(
                """() => {
                  const el = document.querySelector('[role="status"][aria-label="Loading tasks"]');
                  return el ? {pulses: el.querySelectorAll('.animate-pulse').length} : null;
                }"""
            )
            list_shot = shot(p2, shots_dir, "loading-list")
            held_at_list = len(held)
            release()
            p2.wait_for_selector("text=Alpha", timeout=20000)
            detail["list"] = {
                "skeleton_found": bool(found),
                "pulses": (found or {}).get("pulses"),
                "held_requests": held_at_list,
                "screenshot": list_shot,
                "loaded_after_release": True,
            }
            holding["on"] = True
            p2.goto(address + "/board", wait_until="commit", timeout=30000)
            found = poll(
                """() => {
                  const el = document.querySelector('[role="status"][aria-label="Loading tasks"]');
                  return el ? {pulses: el.querySelectorAll('.animate-pulse').length, text: (el.textContent || '').trim()} : null;
                }"""
            )
            board_shot = shot(p2, shots_dir, "loading-board")
            held_at_board = len(held)
            release()
            p2.wait_for_selector("text=Alpha", timeout=20000)
            detail["board"] = {
                "skeleton_found": bool(found),
                "pulses": (found or {}).get("pulses"),
                "status_text": (found or {}).get("text"),
                "held_requests": held_at_board,
                "screenshot": board_shot,
                "loaded_after_release": True,
            }
            holding["on"] = True
            p2.goto(address + "/tasks/TASK-1/alpha", wait_until="commit", timeout=30000)
            found = poll(
                """() => {
                  const el = document.querySelector('article[aria-busy="true"]');
                  const body = document.body.innerText || '';
                  return el ? {
                    ariaLabel: el.getAttribute('aria-label'),
                    ariaBusy: el.getAttribute('aria-busy'),
                    detail_content_absent: !body.includes('Sessions expire'),
                  } : null;
                }"""
            )
            detail_shot = shot(p2, shots_dir, "loading-task-detail")
            held_at_detail = len(held)
            release()
            p2.wait_for_selector("text=Sessions expire", timeout=20000)
            busy_after = p2.evaluate(
                "() => document.querySelector('article[aria-busy=\"true\"]') ? true : false"
            )
            detail["task_detail"] = {
                "busy_found": bool(found),
                "aria_label": (found or {}).get("ariaLabel"),
                "aria_busy": (found or {}).get("ariaBusy"),
                "detail_content_absent_while_loading": (found or {}).get("detail_content_absent"),
                "held_requests": held_at_detail,
                "screenshot": detail_shot,
                "loaded_after_release": True,
                "busy_after_release": busy_after,
            }
            holding["on"] = True
            p2.goto(address + "/statistics", wait_until="commit", timeout=30000)
            found = poll(
                """() => {
                  const els = [...document.querySelectorAll('[role="status"]')];
                  const el = els.find(e => (e.textContent || '').includes('Loading statistics'));
                  return el ? {text: (el.textContent || '').trim()} : null;
                }"""
            )
            held_at_stats = len(held)
            release()
            p2.wait_for_selector("text=Alpha", timeout=20000)
            detail["statistics"] = {
                "skeleton_found": bool(found),
                "status_text": (found or {}).get("text"),
                "held_requests": held_at_stats,
                "loaded_after_release": True,
            }
        finally:
            release()
            ctx2.close()
        return {
            "_passed": (
                detail.get("list", {}).get("skeleton_found") is True
                and detail.get("board", {}).get("skeleton_found") is True
                and detail.get("task_detail", {}).get("busy_found") is True
                and detail.get("task_detail", {}).get("detail_content_absent_while_loading") is True
                and detail.get("task_detail", {}).get("busy_after_release") is False
                and detail.get("statistics", {}).get("skeleton_found") is True
            ),
            **detail,
        }

    step("board_multi_select", j_board_multi_select)
    step("board_intra_column_reorder", j_board_intra_reorder)
    step("loading_states_isolated", j_loading_states)

    external_hosts = sorted(
        {
            u.split("/")[2]
            for u in request_urls
            if u.startswith("http") and "127.0.0.1" not in u and "localhost" not in u
        }
    )
    context.close()
    return {
        "server": server.name,
        "steps": steps,
        "screenshots": shots,
        "dialogs": dialogs,
        "console_errors": console_errors[:20],
        "failed_responses": failed,
        "external_request_hosts": external_hosts,
        "request_count": len(request_urls),
    }


def empty_state_shots(server: Server, browser: Any, shots_dir: Path) -> dict[str, Any]:
    context = browser.new_context(viewport=VIEWPORT, color_scheme="light", locale="en-US")
    context.add_init_script(
        "try { localStorage.setItem('backlog-theme', 'light'); } catch (e) {}"
    )
    page = context.new_page()
    out: dict[str, Any] = {}
    try:
        page.goto(server.address + "/tasks", wait_until="load", timeout=30000)
        settle(page)
        out["empty-tasks"] = shot(page, shots_dir, "empty-tasks")
        out["empty_tasks_body"] = page.inner_text("body")[:500].replace("\n", " | ")
        page.goto(server.address + "/documentation", wait_until="load", timeout=30000)
        settle(page)
        out["empty-documentation"] = shot(page, shots_dir, "empty-documentation")
        out["empty_documentation_body"] = page.inner_text("body")[:500].replace("\n", " | ")
    finally:
        context.close()
    return out


def pixel_diff(oracle_png: Path, candidate_png: Path) -> dict[str, Any]:
    from PIL import Image, ImageChops

    a = Image.open(oracle_png).convert("RGB")
    b = Image.open(candidate_png).convert("RGB")
    if a.size != b.size:
        return {"classification": "structural", "reason": f"size oracle={a.size} candidate={b.size}"}
    diff = ImageChops.difference(a, b)
    total = a.size[0] * a.size[1]
    channels = diff.split()
    peak = ImageChops.lighter(ImageChops.lighter(channels[0], channels[1]), channels[2])
    differing = total - peak.histogram()[0]
    extrema = diff.getextrema()
    max_delta = max(e[1] for e in extrema)
    bbox = diff.getbbox()
    pct = round(100.0 * differing / total, 4) if total else 0.0
    if max_delta == 0:
        classification = "identical"
    elif pct <= 0.5:
        classification = "antialiasing-or-timing"
    else:
        classification = "structural"
    return {
        "classification": classification,
        "differing_pixels_pct": pct,
        "max_channel_delta": max_delta,
        "diff_bbox": list(bbox) if bbox else None,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--oracle-bin", default=str(DEFAULT_ORACLE))
    parser.add_argument(
        "--output-dir", default=str(REPO_ROOT / "compat" / "evidence" / "hdb-20")
    )
    args = parser.parse_args()

    candidate = Path(args.candidate_bin).resolve()
    oracle = Path(args.oracle_bin).resolve()
    if not candidate.is_file() or not oracle.is_file():
        print(json.dumps({"outcome": "BLOCKED", "reason": "binary missing"}))
        return 1
    try:
        from playwright.sync_api import sync_playwright
    except Exception as error:  # pragma: no cover
        print(json.dumps({"outcome": "BLOCKED", "reason": f"playwright unavailable: {error}"}))
        return 1

    output_dir = Path(args.output_dir)
    shots_root = output_dir / "screenshots"
    if shots_root.exists():
        shutil.rmtree(shots_root)
    temp_root = Path(tempfile.mkdtemp(prefix="hdb20-journeys-"))
    servers: list[Server] = []
    result: dict[str, Any] = {
        "schema": "hodei-boards/hdb20-journeys@1",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "fixture": "compat/fixtures/hdb16-populated",
        "fixture_mtime": RECORDED_FIXTURE_MTIME_ISO,
        "viewport": VIEWPORT,
        "servers": {},
        "empty": {},
        "screenshot_diffs": {},
        "limitations": LIMITATIONS,
    }
    browser_version = ""
    try:
        with sync_playwright() as pw:
            try:
                browser = pw.chromium.launch(headless=True)
            except Exception:
                # The headless shell may be absent while the full Chromium
                # build installed by Playwright is present (HDB-16 host).
                import glob

                candidates = sorted(
                    glob.glob("/tmp/muse-pw-browsers/chromium-*/chrome-linux64/chrome")
                    + glob.glob(
                        str(Path.home() / ".cache/ms-playwright/chromium-*/chrome-linux64/chrome")
                    ),
                    reverse=True,
                )
                if not candidates:
                    raise
                browser = pw.chromium.launch(headless=True, executable_path=candidates[0])
            browser_version = browser.version
            result["browser"] = {
                "driver": "playwright",
                "engine": "chromium",
                "version": browser_version,
                "executable": str(pw.chromium.executable_path),
                "headless": True,
                "viewport": VIEWPORT,
                "color_scheme": "light",
                "locale": "en-US",
            }
            for name, binary in (("oracle", oracle), ("candidate", candidate)):
                server = Server(name, binary, FIXTURE, temp_root)
                servers.append(server)
                if not server.ready():
                    result["servers"][name] = {"error": "server did not answer GET /api/status"}
                    continue
                shots_dir = shots_root / name
                shots_dir.mkdir(parents=True, exist_ok=True)
                result["servers"][name] = run_journeys(server, browser, shots_dir)
            for name, binary in (("oracle", oracle), ("candidate", candidate)):
                server = Server(name + "-empty", binary, EMPTY_FIXTURE, temp_root)
                servers.append(server)
                if not server.ready():
                    result["empty"][name] = {"error": "empty server not ready"}
                    continue
                shots_dir = shots_root / f"empty-{name}"
                shots_dir.mkdir(parents=True, exist_ok=True)
                result["empty"][name] = empty_state_shots(server, browser, shots_dir)
            browser.close()
    finally:
        for server in servers:
            server.stop()

    oracle_shots = (result["servers"].get("oracle") or {}).get("screenshots") or {}
    cand_shots = (result["servers"].get("candidate") or {}).get("screenshots") or {}
    for family in sorted(set(oracle_shots) & set(cand_shots)):
        result["screenshot_diffs"][family] = pixel_diff(
            shots_root / "oracle" / f"{family}.png",
            shots_root / "candidate" / f"{family}.png",
        )
    for family in ("empty-tasks", "empty-documentation"):
        result["screenshot_diffs"][family] = pixel_diff(
            shots_root / "empty-oracle" / f"{family}.png",
            shots_root / "empty-candidate" / f"{family}.png",
        )

    def statuses(name: str) -> dict[str, str]:
        steps = (result["servers"].get(name) or {}).get("steps") or []
        return {s["name"]: s["status"] for s in steps}

    oracle_status, cand_status = statuses("oracle"), statuses("candidate")
    result["comparison"] = {
        "oracle_steps": oracle_status,
        "candidate_steps": cand_status,
        "step_status_matches": oracle_status == cand_status,
        "candidate_all_pass": all(v == "PASS" for v in cand_status.values()) and bool(cand_status),
    }
    output_dir.mkdir(parents=True, exist_ok=True)
    (output_dir / "journeys.json").write_text(
        json.dumps(result, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    print(json.dumps(result["comparison"], indent=2))
    structural = {
        k: v for k, v in result["screenshot_diffs"].items() if v.get("classification") == "structural"
    }
    print(json.dumps({"structural_diffs": structural}, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
