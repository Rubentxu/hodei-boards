#!/usr/bin/env python3
"""HDB-16 (PAR-13) AC6 browser smoke against the Rust local server.

Loads the pinned upstream client (served by the candidate server), loads the
project, creates a task, edits it and observes an external file change arrive
live in the open page without reloading. It credits the connection and those
basic flows only: it is not a full UX certificate.

Every step is asserted against the page and against the project through the
API and the file system, and the evidence JSON records the observed values.
Playwright's headless Chromium drives the page; the server is started with its
real options and readiness uses the real 'GET /api/status' route.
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
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
FIXTURE = REPO_ROOT / "compat" / "fixtures" / "hdb16-populated"
sys.path.insert(0, str(Path(__file__).resolve().parent))

from hdb16_fixture import RECORDED_FIXTURE_MTIME_ISO, copy_fixture  # noqa: E402
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-16" / "browser-smoke.json"

LIMITATIONS = [
    "El recorrido acredita la conexion del frontend upstream fijado y los flujos basicos de cargar el proyecto, crear y editar una tarea y observar un cambio externo; no acredita toda la UX.",
    "El servidor Rust sirve un solo proyecto: los manifiestos de workspace multiproyecto pertenecen a PAR-17 y no se recorren aqui.",
    "Las rutas de mantenimiento de PAR-21 siguen respondiendo 501; el cliente las consulta y registra el error sin afectar la conexion ni los flujos basicos.",
    "Se conduce Chromium headless de Playwright; no se acredita un navegador concreto de escritorio ni su render visual.",
    f"Git no versiona los mtimes del fixture: el runner copia el fixture y estampa de forma determinista el instante constante de la grabacion ({RECORDED_FIXTURE_MTIME_ISO}, 1797512666276000000 ns) antes de arrancar el servidor.",
]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def wait_ready(address: str, timeout: float) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(address + "/api/status", timeout=1) as response:
                if response.status == 200:
                    return True
        except Exception:
            time.sleep(0.1)
    return False


def api_get(address: str, path: str) -> Any:
    with urllib.request.urlopen(address + path, timeout=10) as response:
        return json.loads(response.read().decode("utf-8"))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    parser.add_argument("--timeout", type=float, default=30.0)
    args = parser.parse_args()

    candidate = Path(args.candidate_bin).resolve()
    if not candidate.is_file():
        print(json.dumps({"outcome": "BLOCKED", "reason": f"binary {candidate} not found"}))
        return 1
    try:
        from playwright.sync_api import sync_playwright
    except Exception as error:  # pragma: no cover - environment guard
        print(json.dumps({"outcome": "BLOCKED", "reason": f"playwright unavailable: {error}"}))
        return 1

    temp_root = Path(tempfile.mkdtemp(prefix="hdb16-browser-"))
    project = temp_root / "project"
    copy_fixture(FIXTURE, project)
    port = free_port()
    address = f"http://127.0.0.1:{port}"
    server_log = temp_root / "server.log"
    server = subprocess.Popen(
        [str(candidate), "browser", "--port", str(port), "--host", "127.0.0.1"],
        cwd=project,
        stdout=server_log.open("wb"),
        stderr=subprocess.STDOUT,
    )

    steps: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    browser_version = ""
    browser_executable = ""
    try:
        if not wait_ready(address, 30):
            print(json.dumps({"outcome": "FAIL", "reason": "server did not answer GET /api/status"}))
            return 1
        with sync_playwright() as pw:
            browser = pw.chromium.launch(headless=True)
            browser_version = browser.version
            browser_executable = str(pw.chromium.executable_path)
            page = browser.new_page(viewport={"width": 1440, "height": 1000})
            websockets: list[str] = []
            console_errors: list[str] = []
            responses: list[tuple[int, str, str]] = []
            page.on("websocket", lambda socket: websockets.append(socket.url))
            page.on("console", lambda message: console_errors.append(message.text[:200]) if message.type == "error" else None)
            page.on("response", lambda response: responses.append(
                (
                    response.status,
                    response.request.method,
                    response.url.replace(address, ""),
                )
            ))

            def record(name: str, passed: bool, detail: dict[str, Any], error: str | None = None) -> None:
                entry: dict[str, Any] = {"name": name, "status": "PASS" if passed else "FAIL", **detail}
                if error:
                    entry["error"] = error
                steps.append(entry)

            # Step 1: the upstream client loads the project against the Rust server.
            detail: dict[str, Any] = {}
            try:
                page.goto(address + "/", wait_until="load", timeout=args.timeout * 1000)
                page.wait_for_selector("text=HDB-16 Populated", timeout=args.timeout * 1000)
                page.wait_for_selector("text=Alpha", timeout=args.timeout * 1000)
                time.sleep(0.8)
                body = page.inner_text("body")
                tasks_before = api_get(address, "/api/tasks")
                workspace = api_get(address, "/api/workspace")
                detail = {
                    "title": page.title(),
                    "url": page.url.replace(address, ""),
                    "project_name_visible": "HDB-16 Populated" in body,
                    "visible_tasks": [name for name in ("Alpha", "Beta", "Gamma", "Delta") if name in body],
                    "server_disconnected_banner": "Server disconnected" in body,
                    "websockets": websockets,
                    "workspace": workspace,
                    "api_tasks": sorted(task["title"] for task in tasks_before),
                    "loaded_responses": [
                        {"status": status, "method": method, "path": path}
                        for status, method, path in responses
                        if path in ("/", "/api/workspace", "/api/tasks", "/chunk-x36h4g4n.js", "/chunk-t03whq8k.css")
                    ],
                }
                passed = (
                    detail["project_name_visible"]
                    and len(detail["visible_tasks"]) == 4
                    and not detail["server_disconnected_banner"]
                    and any(url.startswith("ws://") for url in websockets)
                    and workspace == {"mode": "single"}
                    and len(tasks_before) == 4
                )
                record("load_project", passed, detail)
            except Exception as error:
                record("load_project", False, detail, str(error))

            created_id = ""
            created_file = ""
            # Step 2: create a task from the client.
            detail = {}
            try:
                page.get_by_role("button", name="New task").click()
                page.get_by_role("textbox", name="Title", exact=True).fill("UI Smoke Task")
                page.locator('[aria-label="Markdown editor"]').first.fill(
                    "Created from the upstream React client."
                )
                page.get_by_role("button", name="Create", exact=True).click()
                page.wait_for_selector("text=UI Smoke Task", timeout=args.timeout * 1000)
                time.sleep(1.0)
                tasks = api_get(address, "/api/tasks")
                created = [task for task in tasks if task["title"] == "UI Smoke Task"]
                assert len(created) == 1, f"expected one created task, got {len(created)}"
                task = created[0]
                created_id = task["id"]
                files = sorted(
                    path.name
                    for path in (project / "backlog" / "tasks").glob("*.md")
                    if "UI-Smoke-Task" in path.name
                )
                assert len(files) == 1, f"expected the task file, got {files}"
                created_file = files[0]
                detail = {
                    "task_id": created_id,
                    "title": task["title"],
                    "description": task["description"],
                    "task_status": task["status"],
                    "file": f"backlog/tasks/{created_file}",
                    "ui_visible": "UI Smoke Task" in page.inner_text("body"),
                    "api_tasks_after": len(tasks),
                }
                passed = (
                    task["description"] == "Created from the upstream React client."
                    and task["status"] == "To Do"
                    and detail["ui_visible"]
                )
                record("create_task", passed, detail)
            except Exception as error:
                record("create_task", False, detail, str(error))

            # Step 3: edit the created task from the client.
            detail = {}
            try:
                assert created_id, "no created task to edit"
                page.get_by_text("UI Smoke Task", exact=True).click()
                page.wait_for_selector("text=Edit", timeout=args.timeout * 1000)
                page.get_by_role("button", name="Edit", exact=True).click()
                page.get_by_role("textbox", name="Title", exact=True).fill("UI Smoke Task Edited")
                page.get_by_role("button", name="Save", exact=True).click()
                deadline = time.time() + args.timeout
                task: dict[str, Any] = {}
                while time.time() < deadline:
                    task = api_get(address, f"/api/tasks/{created_id}")
                    if task.get("title") == "UI Smoke Task Edited":
                        break
                    time.sleep(0.2)
                assert task.get("title") == "UI Smoke Task Edited", f"title is {task.get('title')!r}"
                assert task.get("description") == "Created from the upstream React client."
                edited_path = Path(task["filePath"])
                assert edited_path.is_file(), f"edited task file missing at {edited_path}"
                file_text = edited_path.read_text(encoding="utf-8")
                assert "UI Smoke Task Edited" in file_text
                assert "Created from the upstream React client." in file_text
                page.wait_for_selector("text=UI Smoke Task Edited", timeout=args.timeout * 1000)
                detail = {
                    "task_id": created_id,
                    "title": task["title"],
                    "description": task["description"],
                    "task_status": task["status"],
                    "file": str(edited_path.relative_to(project)),
                    "file_contains_title": "UI Smoke Task Edited" in file_text,
                    "ui_visible": "UI Smoke Task Edited" in page.inner_text("body"),
                }
                record("edit_task", True, detail)
            except Exception as error:
                record("edit_task", False, detail, str(error))

            # Step 4: observe an external file change live in the open page.
            detail = {}
            try:
                page.evaluate("window.__hdb16_no_reload = 'kept'")
                navigation_before = page.evaluate("performance.getEntriesByType('navigation').length")
                beta = project / "backlog" / "tasks" / "task-2 - Beta.md"
                text = beta.read_text(encoding="utf-8")
                assert "title: Beta" in text, "fixture task-2 title missing"
                beta.write_text(text.replace("title: Beta", "title: Beta External", 1), encoding="utf-8")
                page.wait_for_selector("text=Beta External", timeout=args.timeout * 1000)
                marker = page.evaluate("window.__hdb16_no_reload")
                navigation_after = page.evaluate("performance.getEntriesByType('navigation').length")
                task_beta = api_get(address, "/api/tasks/task-2")
                detail = {
                    "external_file": "backlog/tasks/task-2 - Beta.md",
                    "external_title": task_beta["title"],
                    "ui_visible": "Beta External" in page.inner_text("body"),
                    "reload_marker_kept": marker == "kept",
                    "navigation_entries": {"before": navigation_before, "after": navigation_after},
                    "websockets": websockets,
                }
                record(
                    "observe_external_change",
                    task_beta["title"] == "Beta External"
                    and detail["ui_visible"]
                    and detail["reload_marker_kept"]
                    and navigation_before == navigation_after == 1,
                    detail,
                )
            except Exception as error:
                record("observe_external_change", False, detail, str(error))

            observations = {
                "console_errors": console_errors,
                "failed_responses": [
                    {"status": status, "method": method, "path": path}
                    for status, method, path in responses
                    if status >= 400
                ],
            }
            browser.close()
    finally:
        server.terminate()
        try:
            server.wait(timeout=10)
        except subprocess.TimeoutExpired:
            server.kill()
        server_log_tail = ""
        try:
            server_log_tail = server_log.read_text(encoding="utf-8", errors="replace")[-1000:]
        except OSError:
            pass
        shutil.rmtree(temp_root, ignore_errors=True)

    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=REPO_ROOT, capture_output=True, text=True
    ).stdout.strip()
    dirty = bool(
        subprocess.run(
            ["git", "status", "--porcelain"], cwd=REPO_ROOT, capture_output=True, text=True
        ).stdout.strip()
    )
    candidate_version = subprocess.run(
        [str(candidate), "--version"], capture_output=True, text=True
    ).stdout.strip()
    maintenance_501 = any(
        entry["path"] == "/api/tasks/duplicates" and entry["status"] == 501
        for entry in observations.get("failed_responses", [])
    )
    passed = len(steps) == 4 and all(step["status"] == "PASS" for step in steps)
    evidence = {
        "schema": "hodei-boards/hdb16-browser@1",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": {"head": head, "dirty": dirty},
        "candidate": {
            "path": str(candidate),
            "sha256": sha256_file(candidate),
            "version": candidate_version,
        },
        "browser": {
            "driver": "playwright",
            "engine": "chromium",
            "version": browser_version,
            "executable": browser_executable,
            "headless": True,
        },
        "fixture": str(FIXTURE.relative_to(REPO_ROOT)),
        "server": {
            "command": ["hodei-boards", "browser", "--port", "<free>", "--host", "127.0.0.1"],
            "readiness": "GET /api/status",
            "cwd": "copia temporal del fixture",
            "log_tail": server_log_tail,
        },
        "steps": steps,
        "observations": observations,
        "checks": {
            "all_steps_passed": passed,
            "maintenance_route_501_observed": maintenance_501,
        },
        "outcome": "PASS" if passed else "FAIL",
        "reason": None if passed else "some browser smoke steps failed",
        "limitations": LIMITATIONS,
    }
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(evidence, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps({"outcome": evidence["outcome"], "steps": [(step["name"], step["status"]) for step in steps]}, ensure_ascii=False))
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
