#!/usr/bin/env python3
"""Focus-trap evidence harness for the Studio task sheet (HDB-339).

HDB-334 measured the defect twice (its own harness and an independent
cold review): with the task sheet opened by keyboard, 29 of 30 Tab
stops stay inside the ``aria-modal`` panel and Tab 30 escapes from
``studio-task-save`` to ``BODY``, continuing through the page behind
the backdrop. This harness proves the HDB-339 correction (patch 0159,
which reuses the HDB-327 drawer trap pattern in ``StudioTaskPanel``,
plus patch 0160 for the nested archive confirmation the cold review
caught on 0159)
with the exact keyboard sequences that detected the escape:

- ``tab_cycle``: open the sheet by Tab+Enter on the HOD-101 card, then
  30 real Tab presses. Tab 29 must land on ``studio-task-save`` (the
  last control, as in HDB-334) and Tab 30 must wrap to the first
  control instead of escaping. Escape immediately afterwards (focus
  still inside the panel, the sequencing the cold review used) must
  close the sheet and return focus to the opener card link, measured
  on the raw ``document.activeElement``.
- ``shift_tab_cycle``: fresh keyboard open, one Shift+Tab from the
  initial panel focus, Tab forward until the first control
  (``studio-task-close``) is focused again, then Shift+Tab from that
  first control must wrap to the last control
  (``studio-task-save``), followed by more Shift+Tab steps backwards
  and Escape with focus return to the opener.
- ``nested_dialog_cycle`` (patch 0160): the cold review of patch 0159
  found that opening the archive confirmation from the sheet expelled
  focus back to the panel on the first Tab (the dialog lives outside
  the panel subtree, so the 0159 outside-panel branch fired). This
  sequence opens the sheet by keyboard, Tabs to
  ``studio-task-archive``, presses Enter, then Tab x4 + Shift+Tab x2
  must all stay inside ``task-archive-dialog`` (Cancel reachable by
  Tab), and Escape must close only the dialog and return focus to
  ``studio-task-archive`` with the sheet still open.

Visual regression (AC3) is measured, never repainted: the ``detalle``
state is captured fresh at 1440x900 / 1280x720 / 390x844 in two runs
(determinism), compared against the kit references with the HDB-334
region convention, and delta-measured both against the HDB-334
persisted percentages and pixel-by-pixel against the HDB-334 run2
PNGs. The inherited HDB-314 edge/flat failures stay declared; no
inherited DIFERENCIA case is converted into a PASS here.

Exit-code contract (mirrors HDB-334, no false successes):

- ``0`` — harness integrity holds (kit references verify, seed/CLI
  agrees, run1/run2 agree, every planned check executed and recorded,
  isolation holds). Product verdicts live in the receipt;
  ``--strict-product`` also exits ``1`` when the HDB-339 product
  verdict is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

from hdb308_receipt import (  # noqa: E402
    FIXED_TIME_UTC,
    binary_fingerprint,
    bundle_fingerprint,
    compare_cli_to_seed,
    default_binary as _default_binary_308,
    forge_receipt,
    load_visual,
    receipt_digest,
    sha256_file,
    tree_fingerprint,
    verify_receipt_object,
    verify_references,
)
from hdb308_seed import build_seed  # noqa: E402
from hdb309_receipt import WsServer  # noqa: E402,F401
from hdb333_receipt import _align_dependencies, _align_placeholders  # noqa: E402
from hdb334_receipt import (  # noqa: E402
    FOCUS_JS,
    _ax_summary,
    _focus_key,
    _focused,
    _open_detalle_mouse,
    _restore_sidecar334,
    _seed_review_preview334,
    _sidecar_bytes334,
    _tab_sequence,
    _tab_until,
    edge_tolerance,
    inherited_edge_flat,
    pixel_compare334,
    region_box,
)

VIEWPORTS = [(1440, 900), (1280, 720), (390, 844)]
BASELINE_RECEIPT = REPO_ROOT / "compat" / "evidence" / "hdb-334" / "receipt.json"
BASELINE_PNGS = REPO_ROOT / "compat" / "evidence" / "hdb-334"

NOT_RUN = [
    {
        "item": "Lector de pantalla real (recorrido hablado de la ficha)",
        "cause": "No speech-capture channel in the headless harness: Orca is installed on this host but driving it over headless Chromium and capturing its utterances programmatically is not available in this environment (same cause declared by HDB-334).",
        "substitute": "Chromium accessibility tree via CDP Accessibility.getFullAXTree on the open sheet plus DOM roles/names/live inventory recorded in journeys; browser recorded as Chromium <version> headless via Playwright.",
        "screen_reader": "NOT_RUN (Orca present, not driven)",
    },
    {
        "item": "Pintura en pixeles del anillo de foco",
        "cause": "Focus visibility is measured at computed-style level (outlineStyle/outlineWidth/boxShadow of document.activeElement on every recorded stop); the painted ring pixels are not segmented per control.",
        "substitute": "getComputedStyle of the focused element recorded per Tab/Shift+Tab stop in journeys",
    },
    {
        "item": "Navegador real de usuario fuera de Chromium",
        "cause": "Only the Playwright Chromium headless browser of the harness was exercised; no Safari/Firefox or installed-browser run is claimed.",
        "substitute": "Real Tab/Shift+Tab/Enter/Escape key events in Chromium headless (no pointer, no DOM .focus() shortcuts in the measured sequences)",
    },
    {
        "item": "Revision independiente en frio (goldfish) del parche 0160",
        "cause": "The cold review re-ran on patch 0159 and detected exactly one new defect (the nested archive dialog lost Tab to the panel); patch 0160 corrects it and is measured here, but no independent cold re-review of 0160 itself has run yet.",
        "substitute": "Exact detecting sequences from HDB-334 plus the reviewer's nested-dialog probe (Tab to studio-task-archive, Enter, Tab x4 + Shift+Tab x2, Escape) re-executed here and recorded stop by stop",
    },
]

RAW_ACTIVE_JS = """() => { const a = document.activeElement; if (!a) return null;
  return {tag: a.tagName, testid: a.getAttribute('data-testid'), id: a.id || null,
    role: a.getAttribute('role'), aria: a.getAttribute('aria-label'),
    text: (a.textContent || a.value || '').trim().slice(0, 80),
    inPanel: Boolean(a.closest('[data-testid="studio-task-panel"]')),
    isPanelItself: a.getAttribute('data-testid') === 'studio-task-panel'}; }"""


def _raw_active(page: Any) -> dict[str, Any] | None:
    """document.activeElement as the browser reports it (no abstraction)."""
    try:
        return page.evaluate(RAW_ACTIVE_JS)
    except Exception:
        return None


def _is_opener(raw: dict[str, Any] | None, aid: str) -> bool:
    return bool(raw and raw.get("tag") == "A"
                and (raw.get("aria") or "").startswith(f"Open {aid}:"))


ARCHIVE_DIALOG_JS = """() => { const a = document.activeElement;
  const dlg = document.querySelector('[data-testid="task-archive-dialog"]');
  return {tag: a ? a.tagName : null,
    testid: a ? a.getAttribute('data-testid') : null,
    aria: a ? a.getAttribute('aria-label') : null,
    archiveDialogOpen: Boolean(dlg),
    archiveDialogIsActive: a === dlg,
    inArchiveDialog: Boolean(a && dlg && dlg.contains(a)),
    inPanel: Boolean(a && a.closest && a.closest('[data-testid="studio-task-panel"]')),
    panelOpen: Boolean(document.querySelector('[data-testid="studio-task-panel"]'))}; }"""


def _archive_dialog_state(page: Any) -> dict[str, Any] | None:
    """Focus classification against the nested archive dialog (raw DOM)."""
    try:
        return page.evaluate(ARCHIVE_DIALOG_JS)
    except Exception:
        return None


def _dialog_stop_inside(state: dict[str, Any] | None) -> bool:
    """True when the recorded stop sits inside the open archive dialog."""
    return bool(state and state.get("archiveDialogOpen")
                and state.get("inArchiveDialog"))


def _shift_tab_sequence(page: Any, count: int) -> list[dict[str, Any] | None]:
    seq: list[dict[str, Any] | None] = []
    for _ in range(count):
        page.keyboard.press("Shift+Tab")
        page.wait_for_timeout(35)
        seq.append(_focused(page))
    return seq


def _tab_until_key(page: Any, needle: str, max_tabs: int = 45) -> dict[str, Any]:
    """Real Tab presses until the focused element's key equals ``needle``."""
    seen: list[str | None] = []
    for i in range(max_tabs):
        page.keyboard.press("Tab")
        page.wait_for_timeout(35)
        info = _focused(page)
        key = _focus_key(info)
        seen.append(key)
        if key == needle:
            return {"found": True, "tabs": i + 1, "focused": info, "seen": seen}
    return {"found": False, "tabs": max_tabs, "focused": _focused(page), "seen": seen}


def pixel_delta_between(before: Path, after: Path,
                        box: tuple[int, int, int, int]) -> dict[str, Any]:
    """Measured delta between two captures of the same state (AC3)."""
    from PIL import Image
    import numpy as np
    ref = np.asarray(Image.open(before).convert("RGB")).astype(int)
    cand = np.asarray(Image.open(after).convert("RGB")).astype(int)
    x0, y0, x1, y1 = box
    ref_r, cand_r = ref[y0:y1, x0:x1], cand[y0:y1, x0:x1]
    if ref_r.shape != cand_r.shape:
        return {"verdict": "DIFERENCIA", "error": f"shape mismatch before={ref_r.shape} after={cand_r.shape}"}
    maxdiff = np.abs(ref_r - cand_r).max(axis=2)
    over = int((maxdiff > 32).sum())
    anydiff = int((maxdiff > 0).sum())
    return {
        "pixels_over_32": over,
        "pixels_any_difference": anydiff,
        "region_pixels": int(maxdiff.size),
        "pct_over_32": round(float(over / maxdiff.size * 100.0), 4) if maxdiff.size else 0.0,
        "byte_identical": bool(sha256_file(before) == sha256_file(after)),
        "before_sha256": sha256_file(before),
        "after_sha256": sha256_file(after),
    }


def baseline_334() -> dict[str, Any]:
    """HDB-334 persisted detalle percentages and PNG identities (before)."""
    receipt = json.loads(BASELINE_RECEIPT.read_text(encoding="utf-8"))
    cases = {}
    for case in (receipt.get("visual") or {}).get("run2") or []:
        if case.get("state") == "detalle":
            cases[int(case["width"])] = {
                "pct_over_threshold": case.get("pct_over_threshold"),
                "pixels_over": case.get("pixels_over"),
                "region_pixels": case.get("region_pixels"),
                "verdict": case.get("verdict"),
                "candidate_sha256": case.get("candidate_sha256"),
            }
    pngs = {}
    for width, _height in VIEWPORTS:
        png = BASELINE_PNGS / f"detalle-{width}.png"
        pngs[str(width)] = {
            "file": f"compat/evidence/hdb-334/detalle-{width}.png",
            "sha256": sha256_file(png) if png.is_file() else None,
        }
    return {"receipt": "compat/evidence/hdb-334/receipt.json", "cases": cases, "pngs": pngs}


def capture_detalle(browser: Any, server: WsServer, kit_root: Path,
                    runs_dir: Path, run_label: str,
                    allocated: dict[str, Any]) -> list[dict[str, Any]]:
    """Fresh detalle captures (owner mouse opener, as HDB-334) x3 sizes."""
    cases: list[dict[str, Any]] = []
    outdir = runs_dir / run_label
    outdir.mkdir(parents=True, exist_ok=True)
    aid = str(allocated["HOD-101"])
    for width, height in VIEWPORTS:
        context = browser.new_context(viewport={"width": width, "height": height},
                                      locale="en-US", timezone_id="Europe/Madrid",
                                      color_scheme="light")
        context.add_init_script(
            "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
            "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}")
        page = context.new_page()
        try:
            page.clock.set_fixed_time(FIXED_TIME_UTC)
        except Exception:
            pass
        page.goto(server.address + "/projects/hod/board")
        page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
        page.wait_for_timeout(900)
        _open_detalle_mouse(page, aid)
        page.evaluate("document.fonts.ready")
        shot = outdir / f"detalle-{width}.png"
        page.screenshot(path=str(shot), animations="disabled")
        reference = kit_root / "referencia" / "pantallas" / f"detalle-{width}.png"
        box = region_box("detalle", width, height)
        pixels = pixel_compare334(reference, shot, box)
        inherited = inherited_edge_flat("detalle", width)
        tol = edge_tolerance(width)
        edge_pass = (inherited["edge_max_delta"] is not None
                     and float(inherited["edge_max_delta"]) <= tol)
        flat_pass = (inherited["flat_max_delta"] is not None
                     and float(inherited["flat_max_delta"]) <= 5)
        inherited_complete = bool(inherited["found"] and edge_pass and flat_pass)
        verdict = ("REQUIERE_REVISION"
                   if pixels.get("verdict") == "REQUIERE_REVISION" and inherited_complete
                   else "DIFERENCIA")
        cases.append({
            "state": "detalle", "width": width, "height": height,
            "reference": str(reference.relative_to(kit_root)),
            "candidate": str(shot), "candidate_sha256": sha256_file(shot),
            "verdict": verdict, "pixel_verdict": pixels.get("verdict"),
            "pct_over_threshold": pixels.get("pct_over_threshold"),
            "pixels_over": pixels.get("pixels_over"),
            "region_pixels": pixels.get("region_pixels"),
            "region_box": list(box), "outlier_bbox": pixels.get("outlier_bbox"),
            "edge_max_delta_inherited": inherited["edge_max_delta"],
            "edge_tolerance_px": tol, "edge_pass_inherited": edge_pass,
            "flat_max_delta_inherited": inherited["flat_max_delta"],
            "flat_pass_inherited": flat_pass,
            "inherited_source": inherited["source"],
            "inherited_owner_verdict": inherited.get("owner_verdict"),
            "inherited_found": inherited["found"],
        })
        page.close()
        context.close()
    return cases


def _open_by_keyboard(page: Any, server: WsServer, aid: str) -> dict[str, Any]:
    """Tab (no pointer) to the HOD-101 card opener and Enter into the sheet."""
    page.goto(server.address + "/projects/hod/board")
    page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
    page.wait_for_timeout(900)
    reached = _tab_until(page, "aria_prefix", f"Open {aid}:")
    opener_raw = _raw_active(page) if reached["found"] else None
    opened = False
    if reached["found"]:
        page.keyboard.press("Enter")
        try:
            page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
            opened = True
        except Exception:
            opened = False
        page.wait_for_timeout(700)
    return {
        "reached_by_tab": bool(reached["found"]), "tabs_to_opener": reached["tabs"],
        "opener_key": _focus_key(reached.get("focused")) if reached["found"] else None,
        "opener_document_active_element": opener_raw,
        "opened_panel": opened,
        "initial_focus": _focused(page),
        "initial_document_active_element": _raw_active(page),
    }


def _escape_record(page: Any, aid: str) -> dict[str, Any]:
    page.keyboard.press("Escape")
    page.wait_for_timeout(700)
    panel_gone = page.locator('[data-testid="studio-task-panel"]').count() == 0
    raw_after = _raw_active(page)
    return {
        "escape_closed_panel": bool(panel_gone),
        "focus_after_escape": _focused(page),
        "document_active_element_after_escape": raw_after,
        "focus_returned_to_opener": _is_opener(raw_after, aid),
        "returned_to_opener_element": None if raw_after is None else {
            "tag": raw_after.get("tag"), "aria": raw_after.get("aria"),
            "testid": raw_after.get("testid")},
    }


def keyboard_journeys(browser: Any, server: WsServer,
                      allocated: dict[str, Any]) -> dict[str, Any]:
    aid = str(allocated["HOD-101"])
    page_errors: list[str] = []
    ctx = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
                              timezone_id="Europe/Madrid", color_scheme="light")
    ctx.add_init_script(
        "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
        "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}")
    # --- Sequence A: 30 Tab from the keyboard open (the HDB-334 sequence) ---
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"tab_cycle: {exc}"))
    opening = _open_by_keyboard(page, server, aid)
    seq: list[dict[str, Any] | None] = []
    escape_a: dict[str, Any] = {}
    ax: dict[str, Any] = {}
    if opening["opened_panel"]:
        ax = _ax_summary(page)
        seq = _tab_sequence(page, 30)
        escape_a = _escape_record(page, aid)
    keys = [_focus_key(s) for s in seq]
    inside = [bool(s and s.get("inPanel")) for s in seq]
    tab_cycle = {
        **opening,
        "ax_tree_open_sheet": ax,
        "sequence": "Tab x30 from the keyboard-opened sheet, recording document.activeElement after each press; Escape immediately after Tab 30 with no further navigation",
        "trap_tabs_total": len(seq),
        "trap_tabs_inside_panel": sum(1 for s in seq if s and s.get("inPanel")),
        "trap_all_inside": bool(seq) and all(inside),
        "trap_keys": keys,
        "tab_stops": seq,
        "tab29_key": keys[28] if len(keys) >= 29 else None,
        "tab30_key": keys[29] if len(keys) >= 30 else None,
        "tab1_key": keys[0] if keys else None,
        "tab30_wraps_to_first": bool(len(keys) >= 30 and keys[29] == keys[0] and keys[0] is not None),
        "no_body_stop": bool(seq) and all((s or {}).get("tag") != "BODY" for s in seq),
        "escape_after_tab30": escape_a,
        "result": "PASS" if (
            opening["reached_by_tab"] and opening["opened_panel"]
            and len(seq) == 30 and all(inside)
            and (len(keys) >= 29 and keys[28] == "studio-task-save")
            and (len(keys) >= 30 and keys[29] == keys[0])
            and escape_a.get("escape_closed_panel")
            and escape_a.get("focus_returned_to_opener")) else "FAIL",
    }
    page.close()
    # --- Sequence B: Shift+Tab from the first control wraps to the last ---
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"shift_tab_cycle: {exc}"))
    opening_b = _open_by_keyboard(page, server, aid)
    shift_legs: dict[str, Any] = {}
    escape_b: dict[str, Any] = {}
    if opening_b["opened_panel"]:
        # B1: Shift+Tab straight from the initial focus on open.
        seq_b1 = _shift_tab_sequence(page, 1)
        # B2: Tab forward until the first control (studio-task-close).
        to_first = _tab_until_key(page, "studio-task-close")
        # B3: Shift+Tab from the first control must wrap to the last,
        # then keep stepping backwards inside the panel.
        seq_b3 = _shift_tab_sequence(page, 3)
        # B4: Tab forward until the last control, then one more Tab wraps.
        to_last = _tab_until_key(page, "studio-task-save")
        wrap_seq = _tab_sequence(page, 1)
        escape_b = _escape_record(page, aid)
        shift_legs = {
            "shift_tab_from_initial": seq_b1,
            "shift_tab_from_initial_key": _focus_key(seq_b1[0]) if seq_b1 else None,
            "shift_tab_from_initial_inside": bool(seq_b1 and seq_b1[0] and seq_b1[0].get("inPanel")),
            "tab_until_first": to_first,
            "shift_tab_from_first_sequence": seq_b3,
            "shift_tab_from_first_keys": [_focus_key(s) for s in seq_b3],
            "shift_tab_from_first_inside": [bool(s and s.get("inPanel")) for s in seq_b3],
            "tab_until_last": to_last,
            "tab_after_last_key": _focus_key(wrap_seq[0]) if wrap_seq else None,
            "tab_after_last_inside": bool(wrap_seq and wrap_seq[0] and wrap_seq[0].get("inPanel")),
            "escape_after_shift_cycle": escape_b,
        }
    b3_keys = shift_legs.get("shift_tab_from_first_keys") or []
    shift_cycle = {
        **opening_b,
        "sequence": "fresh keyboard open; Shift+Tab x1 from the initial focus; Tab until studio-task-close (first); Shift+Tab x3 (first must wrap to studio-task-save); Tab until studio-task-save; Tab x1 (must wrap to first); Escape",
        **shift_legs,
        "shift_tab_from_first_wraps_to_last": bool(b3_keys and b3_keys[0] == "studio-task-save"),
        "result": "PASS" if (
            opening_b["reached_by_tab"] and opening_b["opened_panel"]
            and shift_legs.get("shift_tab_from_initial_inside")
            and (shift_legs.get("tab_until_first") or {}).get("found")
            and bool(b3_keys) and b3_keys[0] == "studio-task-save"
            and all(shift_legs.get("shift_tab_from_first_inside") or [])
            and (shift_legs.get("tab_until_last") or {}).get("found")
            and shift_legs.get("tab_after_last_key") == "studio-task-close"
            and shift_legs.get("tab_after_last_inside")
            and escape_b.get("escape_closed_panel")
            and escape_b.get("focus_returned_to_opener")) else "FAIL",
    }
    page.close()
    # --- Sequence C: the nested archive confirmation owns Tab (0160) ---
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"nested_dialog_cycle: {exc}"))
    opening_c = _open_by_keyboard(page, server, aid)
    nested_legs: dict[str, Any] = {}
    if opening_c["opened_panel"]:
        to_archive = _tab_until_key(page, "studio-task-archive")
        dialog_opened = False
        initial_dialog_state: dict[str, Any] | None = None
        tab_stops: list[dict[str, Any]] = []
        shift_stops: list[dict[str, Any]] = []
        escape_c: dict[str, Any] = {}
        archive_raw_before_enter: dict[str, Any] | None = None
        if to_archive.get("found"):
            archive_raw_before_enter = _raw_active(page)
            page.keyboard.press("Enter")
            try:
                page.wait_for_selector('[data-testid="task-archive-dialog"]', timeout=15000)
                dialog_opened = True
            except Exception:
                dialog_opened = False
            page.wait_for_timeout(700)
            if dialog_opened:
                initial_dialog_state = _archive_dialog_state(page)
                for _ in range(4):
                    page.keyboard.press("Tab")
                    page.wait_for_timeout(35)
                    tab_stops.append({"focused": _focused(page),
                                      "dialog_state": _archive_dialog_state(page)})
                for _ in range(2):
                    page.keyboard.press("Shift+Tab")
                    page.wait_for_timeout(35)
                    shift_stops.append({"focused": _focused(page),
                                        "dialog_state": _archive_dialog_state(page)})
                page.keyboard.press("Escape")
                page.wait_for_timeout(700)
                raw_after_c = _raw_active(page)
                escape_c = {
                    "escape_closed_dialog": page.locator(
                        '[data-testid="task-archive-dialog"]').count() == 0,
                    "panel_still_open": page.locator(
                        '[data-testid="studio-task-panel"]').count() > 0,
                    "focus_after_escape": _focused(page),
                    "document_active_element_after_escape": raw_after_c,
                    "focus_returned_to_archive": bool(
                        raw_after_c and raw_after_c.get("testid") == "studio-task-archive"),
                }
        tab_keys_c = [_focus_key(s["focused"]) for s in tab_stops]
        shift_keys_c = [_focus_key(s["focused"]) for s in shift_stops]
        all_stops_c = tab_stops + shift_stops
        nested_legs = {
            "tab_until_archive": to_archive,
            "archive_button_focused_before_enter": archive_raw_before_enter,
            "dialog_opened": dialog_opened,
            "initial_dialog_state": initial_dialog_state,
            "tab_stops": tab_stops,
            "tab_keys": tab_keys_c,
            "shift_tab_stops": shift_stops,
            "shift_tab_keys": shift_keys_c,
            "all_stops_inside_dialog": bool(all_stops_c) and all(
                _dialog_stop_inside(s["dialog_state"]) for s in all_stops_c),
            "cancel_reached_by_tab": "task-archive-cancel" in tab_keys_c,
            "no_panel_close_stop": "studio-task-close" not in (tab_keys_c + shift_keys_c),
            "escape_after_dialog_cycle": escape_c,
        }
    nested_cycle = {
        **opening_c,
        "sequence": "fresh keyboard open; Tab until studio-task-archive; Enter opens task-archive-dialog (focus on its container); Tab x4 + Shift+Tab x2 must stay inside the dialog with Cancel reachable by Tab; Escape closes only the dialog and returns focus to studio-task-archive with the sheet still open",
        **nested_legs,
        "result": "PASS" if (
            opening_c["reached_by_tab"] and opening_c["opened_panel"]
            and (nested_legs.get("tab_until_archive") or {}).get("found")
            and nested_legs.get("dialog_opened")
            and (nested_legs.get("initial_dialog_state") or {}).get("inArchiveDialog")
            and nested_legs.get("all_stops_inside_dialog")
            and nested_legs.get("cancel_reached_by_tab")
            and nested_legs.get("no_panel_close_stop")
            and (nested_legs.get("escape_after_dialog_cycle") or {}).get("escape_closed_dialog")
            and (nested_legs.get("escape_after_dialog_cycle") or {}).get("panel_still_open")
            and (nested_legs.get("escape_after_dialog_cycle") or {}).get("focus_returned_to_archive")) else "FAIL",
    }
    page.close()
    ctx.close()
    return {
        "browser": browser.version,
        "tab_cycle": tab_cycle,
        "shift_tab_cycle": shift_cycle,
        "nested_dialog_cycle": nested_cycle,
        "page_errors": page_errors,
    }


def default_binary() -> Path | None:
    return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
    proc = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "status", "--porcelain"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False)
    raw = proc.stdout if proc.returncode == 0 else ""
    lines = [line for line in raw.splitlines() if "compat/evidence/hdb-339" not in line]
    return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary or default_binary()
    kit_root: Path = args.kit
    if not binary or not Path(binary).is_file():
        print("HDB339 BLOCKED: release binary not found (build it or pass --binary)")
        return 2
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB339 BLOCKED: kit not found at {kit_root} (pass --kit)")
        return 2
    try:
        from playwright.sync_api import sync_playwright  # noqa: F401
    except Exception as exc:  # noqa: BLE001
        print(f"HDB339 BLOCKED: playwright unavailable: {exc}")
        return 2
    integrity_failures: list[str] = []
    out_dir: Path = args.out
    out_dir.mkdir(parents=True, exist_ok=True)
    if args.workdir:
        work_root = Path(args.workdir)
        work_root.mkdir(parents=True, exist_ok=True)
    else:
        work_root = Path(tempfile.mkdtemp(prefix="hdb339-"))
    receipt: dict[str, Any] = {
        "tarea": "HDB-339",
        "alcance": "Cerrar la trampa de foco de la ficha de detalle de tarea (HDB-314): Tab/Shift+Tab ciclan dentro del panel aria-modal sin escapar a BODY tras studio-task-save, y Escape cierra devolviendo el foco al elemento abridor, verificado por teclado real con las secuencias exactas que detectaron el defecto en HDB-334; sin regresion visual en detalle a 1440x900/1280x720/390x844 frente a la evidencia heredada de HDB-334 (delta medido, ningun FAIL heredado convertido en PASS)",
        "metodo": {
            "keyboard_tab_cycle": "Tab+Enter opens the sheet on the HOD-101 card (no pointer); Tab x30 recording document.activeElement after each real press; Escape immediately after Tab 30. Trap PASS requires Tab 29 = studio-task-save (last, as HDB-334), Tab 30 = Tab 1 key (wrap to first), 30/30 stops inside the panel and no BODY stop.",
            "keyboard_shift_tab_cycle": "fresh keyboard open; Shift+Tab x1 from the initial focus; Tab until studio-task-close (first); Shift+Tab x3 (first wraps to studio-task-save); Tab until studio-task-save; Tab x1 wraps to first; Escape. Every stop must stay inside the panel.",
            "keyboard_nested_dialog": "fresh keyboard open; Tab until studio-task-archive; Enter opens task-archive-dialog with focus on its container; Tab x4 + Shift+Tab x2 recorded against the dialog subtree (Cancel reachable by Tab, no studio-task-close stop); Escape closes only the dialog, leaves the sheet open and returns focus to studio-task-archive. Patch 0160 makes the panel handler bail without preventDefault while another aria-modal dialog is open or focused, so the Modal capture trap owns Tab.",
            "escape_focus_return": "raw document.activeElement (tag/aria-label/testid) after Escape must be the opener card link (tag A, aria-label starting 'Open HOD-101:'); panel must be gone from the DOM.",
            "visual": "fresh detalle captures x3 sizes in 2 runs (determinism), kit-reference pixel budget (max RGB diff > 32, <= 1%) in the HDB-334 region (x=[234,W) desktop / x=[0,W) mobile, y=[0,H)); edges/flats inherited declared from HDB-314 receipt, never repainted",
            "visual_delta_vs_hdb334": "per-size pixel delta between the fresh run2 PNG and the persisted HDB-334 run2 PNG in the same region, plus pct_over_threshold delta in percentage points against the HDB-334 receipt; inherited DIFERENCIA verdicts are preserved as measured",
            "verdict_separation": "harness_integrity = plan executed completely (kit, seed/CLI, determinism, isolation, no harness/page errors); HDB-339 product verdict = keyboard cycles + Escape return + no visual worsening vs the HDB-334 baseline. The inherited detalle visual verdict remains DIFERENCIA and is not repainted.",
            "screen_reader_substitute": "CDP Accessibility.getFullAXTree summary on the open sheet + DOM roles/names; real SR NOT_RUN (see not_run)",
        },
    }
    user_backlog_before = tree_fingerprint(REPO_ROOT / "backlog")
    repo_status_before = _repo_status_excluding_evidence()
    run1_cases: list[dict[str, Any]] = []
    run2_cases: list[dict[str, Any]] = []
    journeys: dict[str, Any] = {}
    cli_run1: dict[str, Any] = {}
    cli_run2: dict[str, Any] = {}
    alignment_run1: dict[str, Any] = {}
    alignment_run2: dict[str, Any] = {}
    dep_alignment_run1: dict[str, Any] = {}
    dep_alignment_run2: dict[str, Any] = {}
    preview_info: dict[str, Any] = {}
    try:
        visual_rows, manifest = load_visual(kit_root)
        kit_check = verify_references(kit_root, manifest)
        r9_27 = [r for r in visual_rows if r.get("Caso") == "R9-27"]
        manifest_doc = {
            "visual_rows": len(visual_rows), "unique_references": len(manifest),
            "r9_27_rows": len(r9_27),
            "r9_27_states": sorted(set(r["Estado"] for r in r9_27)),
            "sha256sums_entries": kit_check["sha256sums_entries"],
            "entries": [{"reference": e["reference"], "sha256": e["sha256_expected"],
                         "row_count": e["row_count"], "cases": sorted(set(e["cases"])),
                         "sizes": sorted(set(e["sizes"]))} for e in manifest],
        }
        manifest_path = out_dir / "reference-manifest.json"
        manifest_path.write_text(json.dumps(manifest_doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        receipt["kit"] = {
            "unique_references": len(manifest), "visual_rows": len(visual_rows),
            "r9_27_rows": len(r9_27), "r9_27_states": sorted(set(r["Estado"] for r in r9_27)),
            "checked": kit_check["checked"], "missing": kit_check["missing"],
            "altered": kit_check["altered"], "total_reference_bytes": kit_check["total_bytes"],
            "reference_manifest_sha256": sha256_file(manifest_path),
        }
        if kit_check["missing"] or kit_check["altered"] or kit_check["checked"] != len(manifest):
            integrity_failures.append("reference verification failed")
        receipt["binario"] = binary_fingerprint(Path(binary))
        bo_env = os.environ.get("HDB339_BUILD_ONCE", "")
        bo_path = Path(bo_env) if bo_env else None
        if bo_path is not None and bo_path.is_file():
            bo_doc = json.loads(bo_path.read_text(encoding="utf-8"))
            bo_artifact = (bo_doc.get("artifact") or {}).get("sha256")
            receipt["binario"]["build_once_receipt"] = {
                "file": "build-once-receipt.json", "sha256": sha256_file(bo_path),
                "source_sha": bo_doc.get("source_sha"), "artifact_sha256": bo_artifact,
                "artifact_matches": bo_artifact == receipt["binario"].get("sha256"),
            }
            if not receipt["binario"]["build_once_receipt"]["artifact_matches"]:
                integrity_failures.append("build-once receipt artifact does not match the tested binary")
            shutil.copy2(bo_path, out_dir / "build-once-receipt.json")
        else:
            receipt["binario"]["build_once_receipt"] = "NOT_FOUND"
            integrity_failures.append("build-once receipt not provided (HDB339_BUILD_ONCE)")
        receipt["bundle"] = bundle_fingerprint()
        receipt["baseline_334"] = baseline_334()
        seed_data = json.loads((kit_root / "referencia" / "pantallas" / "semilla.json").read_text(encoding="utf-8"))
        master = work_root / "master-seed"
        master.mkdir(parents=True, exist_ok=True)
        id_map = build_seed(Path(binary), kit_root, master)
        (master / "id-map.json").write_text(json.dumps(id_map, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        ws_lines = ["projects:"] + [f"  {p.lower()}: {{path: {id_map['projects'][p]['dir']}}}" for p in ("HOD", "PK", "ND")]
        (master / "backlog-workspace.yml").write_text("\n".join(ws_lines) + "\n", encoding="utf-8")
        counts_ok = id_map["board_counts_hod"] == {"Pendiente": 4, "En curso": 3, "Terminada": 3}
        if not counts_ok:
            integrity_failures.append(f"HOD board counts {id_map['board_counts_hod']} != 4/3/3")
        allocated = {r["seed_key"]: r.get("allocated_id") for r in id_map["tasks"]}
        receipt["seed"] = {"projects": id_map["projects"], "board_counts_hod": id_map["board_counts_hod"],
                           "board_counts_ok": counts_ok, "allocated": allocated}
        runs_dir = work_root / "runs"
        run_dir = work_root / "run-seed"

        def fresh_copy() -> None:
            if run_dir.exists():
                shutil.rmtree(run_dir)
            shutil.copytree(master, run_dir)

        def hod_in_run() -> Path:
            return run_dir / id_map["projects"]["HOD"]["dir"]

        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(args=["--disable-gpu", "--disable-lcd-text"])
            receipt["browser_version"] = browser.version
            fresh_copy()
            server1 = WsServer(Path(binary), run_dir, work_root / "run1-server.log", "/api/workspace")
            if not server1.ready():
                integrity_failures.append("run1 server did not become ready")
            else:
                cli_run1 = compare_cli_to_seed(id_map["tasks"], Path(binary), run_dir, seed_data)
                if cli_run1["mismatches"]:
                    integrity_failures.append(f"run1 CLI/seed mismatches: {cli_run1['mismatches'][:4]}")
                alignment_run1 = _align_placeholders(hod_in_run())
                dep_alignment_run1 = _align_dependencies(run_dir, id_map, seed_data)
                preview = _seed_review_preview334(Path(binary), hod_in_run(), str(allocated["HOD-101"]))
                preview_info = {
                    "taskId": str(allocated["HOD-101"]), "actor": "Ada",
                    "proposedTitle": "Comparar original, propuesta y versión vigente",
                    "token": preview.get("token"),
                    "note": "pending proposal minted via CLI in the lab copy only (HDB-328/HDB-334 detalle capture condition: the sheet shows the Proponer cambio button); sidecar absent from the pristine seed",
                }
                sidecar = _sidecar_bytes334(hod_in_run())
                run1_cases = capture_detalle(browser, server1, kit_root, runs_dir, "run1", allocated)
            server1.stop()
            fresh_copy()
            server2 = WsServer(Path(binary), run_dir, work_root / "run2-server.log", "/api/workspace")
            if not server2.ready():
                integrity_failures.append("run2 server did not become ready")
            else:
                cli_run2 = compare_cli_to_seed(id_map["tasks"], Path(binary), run_dir, seed_data)
                if cli_run2["mismatches"]:
                    integrity_failures.append(f"run2 CLI/seed mismatches: {cli_run2['mismatches'][:4]}")
                alignment_run2 = _align_placeholders(hod_in_run())
                dep_alignment_run2 = _align_dependencies(run_dir, id_map, seed_data)
                _restore_sidecar334(hod_in_run(), sidecar)
                run2_cases = capture_detalle(browser, server2, kit_root, runs_dir, "run2", allocated)
                journeys = keyboard_journeys(browser, server2, allocated)
            server2.stop()
            browser.close()
            for case in run2_cases:
                src = Path(case["candidate"])
                if src.is_file():
                    shutil.copy2(src, out_dir / src.name)
        receipt["seed"]["review_preview"] = preview_info
        receipt["seed"]["conditions"] = {
            "dependency_alignment": "applied globally as in HDB-334 (flujo/relaciones need HOD-101->ND-101)",
            "review_preview": "pending Ada proposal on HOD-101 minted via CLI in lab copies (HDB-328/HDB-334 detalle capture condition)",
            "placeholder_alignment": "105 R9-01 placeholders removed from lab copies only (all owners' discipline)",
        }
        receipt["seed"]["placeholder_alignment"] = {"run1": alignment_run1, "run2": alignment_run2}
        receipt["seed"]["dependency_alignment"] = {"run1": dep_alignment_run1, "run2": dep_alignment_run2}
        receipt["seed_cli"] = {"run1": {k: cli_run1.get(k) for k in ("checked", "mismatches") if k in cli_run1},
                               "run2": {k: cli_run2.get(k) for k in ("checked", "mismatches") if k in cli_run2}}
        # Visual determinism run1/run2 and delta against the HDB-334 baseline.
        determinism = []
        by_key1 = {(c["state"], c["width"]): c for c in run1_cases}
        for case in run2_cases:
            other = by_key1.get((case["state"], case["width"]))
            if other is None:
                determinism.append({"case": f'{case["state"]}-{case["width"]}', "ok": False, "detail": "missing in run1"})
                continue
            pct_delta = abs((case.get("pct_over_threshold") or 0) - (other.get("pct_over_threshold") or 0))
            determinism.append({"case": f'{case["state"]}-{case["width"]}',
                                "ok": bool(case["verdict"] == other["verdict"] and pct_delta <= 0.05),
                                "verdict_run1": other["verdict"], "verdict_run2": case["verdict"],
                                "pct_delta": round(pct_delta, 3),
                                "sha_run1": other.get("candidate_sha256"), "sha_run2": case.get("candidate_sha256")})
        if len(run2_cases) != 3 or not all(d["ok"] for d in determinism):
            integrity_failures.append(f"run1/run2 determinism diverged (n={len(determinism)})")
        base_cases = receipt["baseline_334"]["cases"]
        delta_vs_334: dict[str, Any] = {}
        for case in run2_cases:
            width = int(case["width"])
            base = base_cases.get(width, {})
            before_png = BASELINE_PNGS / f"detalle-{width}.png"
            after_png = out_dir / f"detalle-{width}.png"
            box = tuple(case["region_box"])  # type: ignore[arg-type]
            png_delta = (pixel_delta_between(before_png, after_png, box)
                         if before_png.is_file() and after_png.is_file()
                         else {"error": "missing before/after PNG"})
            fresh_pct = case.get("pct_over_threshold")
            base_pct = base.get("pct_over_threshold")
            delta_vs_334[str(width)] = {
                **png_delta,
                "fresh_pct_over_threshold": fresh_pct,
                "hdb334_pct_over_threshold": base_pct,
                "pct_delta_pp_vs_hdb334": (round(abs((fresh_pct or 0) - (base_pct or 0)), 3)
                                           if fresh_pct is not None and base_pct is not None else None),
                "fresh_pixels_over": case.get("pixels_over"),
                "hdb334_pixels_over": base.get("pixels_over"),
                "fresh_verdict": case.get("verdict"),
                "hdb334_verdict": base.get("verdict"),
                "edge_max_delta_inherited_hdb314": case.get("edge_max_delta_inherited"),
                "flat_max_delta_inherited_hdb314": case.get("flat_max_delta_inherited"),
            }
        visual_no_worsening = bool(run2_cases) and all(
            (d.get("pct_delta_pp_vs_hdb334") is not None and d["pct_delta_pp_vs_hdb334"] <= 0.05)
            for d in delta_vs_334.values())
        receipt["visual"] = {"run1": run1_cases, "run2": run2_cases,
                             "persisted_run": "run2",
                             "run1_note": "run1 PNGs not persisted; per-case candidate_sha256 recorded for both runs",
                             "determinism": determinism,
                             "delta_vs_hdb334": delta_vs_334,
                             "no_worsening_vs_hdb334": visual_no_worsening,
                             "inherited_visual_verdict": "DIFERENCIA (HDB-314 edges/flats failed in its own delivery and pixels exceed budget; preserved unchanged, never repainted as PASS)"}
        receipt["journeys"] = journeys
        if journeys.get("page_errors"):
            integrity_failures.append(f"page errors during journeys: {journeys['page_errors'][:6]}")
        keyboard_pass = bool(
            (journeys.get("tab_cycle") or {}).get("result") == "PASS"
            and (journeys.get("shift_tab_cycle") or {}).get("result") == "PASS"
            and (journeys.get("nested_dialog_cycle") or {}).get("result") == "PASS")
        receipt["keyboard_pass"] = keyboard_pass
        receipt["not_run"] = NOT_RUN
        product_pass = bool(keyboard_pass and visual_no_worsening
                            and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
                            and len(run1_cases) == 3 and len(run2_cases) == 3)
        receipt["verdict"] = "PASS" if product_pass else "FAIL"
        receipt["verdict_detail"] = (
            "HDB-339 ACs met: Tab x30 and Shift+Tab cycles stay inside the sheet (Tab 30 wraps from studio-task-save to the first control; Shift+Tab from the first control wraps to studio-task-save), Escape closes and returns focus to the opener card link measured on document.activeElement in both sequences, and the nested archive confirmation (patch 0160) keeps Tab/Shift+Tab inside task-archive-dialog with Cancel reachable by Tab and Escape returning focus to studio-task-archive with the sheet still open; detalle visual percentages unchanged vs HDB-334 within 0.05pp (inherited DIFERENCIA preserved, delta measured per size)."
            if product_pass else
            "HDB-339 product FAIL: see journeys.tab_cycle / journeys.shift_tab_cycle / journeys.nested_dialog_cycle results and visual.delta_vs_hdb334; inherited failures are never repainted as PASS.")
    except Exception as exc:  # noqa: BLE001
        import traceback
        traceback.print_exc()
        integrity_failures.append(f"fatal harness error: {type(exc).__name__}: {exc}")
        receipt["verdict"] = "FAIL"
        receipt["verdict_detail"] = "harness error; see integrity_failures"
    finally:
        if not args.keep_workdir:
            shutil.rmtree(work_root, ignore_errors=True)
    user_backlog_after = tree_fingerprint(REPO_ROOT / "backlog")
    isolation_ok = (user_backlog_before == user_backlog_after
                    and repo_status_before == _repo_status_excluding_evidence()
                    and (args.keep_workdir or not work_root.exists()))
    receipt.setdefault("seguridad_regresion", {})
    receipt["seguridad_regresion"]["isolation"] = {
        "seed_only_in_temp_workdir": True, "workdir_removed": not work_root.exists(),
        "user_backlog_unchanged": user_backlog_before == user_backlog_after,
        "repo_status_excluding_evidence_unchanged": repo_status_before == _repo_status_excluding_evidence(),
        "repo_status_before_excluding_evidence": repo_status_before[:2000],
        "repo_status_after_excluding_evidence": _repo_status_excluding_evidence()[:2000],
        "ok": isolation_ok,
    }
    if not isolation_ok:
        integrity_failures.append("isolation breach: user project or worktree changed outside evidence")
    receipt["harness_integrity"] = {"status": "PASS" if not integrity_failures else "FAIL",
                                    "failures": integrity_failures}
    # Round-trip through JSON before digesting: in-memory int dict keys
    # (baseline_334 cases) canonicalize in numeric order, but verify reads
    # string keys back in lexicographic order, which broke the self-hash.
    receipt = json.loads(json.dumps(receipt, ensure_ascii=False))
    receipt["receipt_sha256"] = receipt_digest(receipt)
    receipt_path = out_dir / "receipt.json"
    receipt_path.write_text(json.dumps(receipt, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    for case in receipt.get("visual", {}).get("run2", []):
        print(f"HDB339 visual detalle {case.get('width')}: {case.get('verdict')} pct={case.get('pct_over_threshold')}")
    print(f"HDB339 keyboard tab_cycle: {(receipt.get('journeys') or {}).get('tab_cycle', {}).get('result')} shift_tab_cycle: {(receipt.get('journeys') or {}).get('shift_tab_cycle', {}).get('result')} nested_dialog_cycle: {(receipt.get('journeys') or {}).get('nested_dialog_cycle', {}).get('result')}")
    print(f"HDB339 product verdict: {receipt.get('verdict')}")
    print(f"HDB339 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
    print(f"HDB339 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
    if integrity_failures:
        return 1
    if args.strict_product and receipt.get("verdict") != "PASS":
        return 1
    return 0


def self_test() -> int:
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB339-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
        if not ok:
            failures.append(name)

    genuine = {"tarea": "HDB-339", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
    genuine["receipt_sha256"] = receipt_digest(genuine)
    ok_genuine, _ = verify_receipt_object(genuine)
    expect("genuine-receipt-verifies", ok_genuine)
    ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
    expect("forged-receipt-detected", not ok_forged, detail)
    expect("region-desktop", region_box("detalle", 1440, 900) == (234, 0, 1440, 900))
    expect("region-mobile", region_box("detalle", 390, 844) == (0, 0, 390, 844))
    expect("edge-tolerances", edge_tolerance(1440) == 4.0 and edge_tolerance(390) == 6.0)
    expect("opener-raw-active-element", _is_opener(
        {"tag": "A", "aria": "Open HOD-101: Validar el destino"}, "HOD-101"))
    expect("opener-rejects-body", not _is_opener({"tag": "BODY", "aria": None}, "HOD-101"))
    expect("opener-rejects-other-card", not _is_opener(
        {"tag": "A", "aria": "Open HOD-102: Otra"}, "HOD-101"))
    expect("opener-rejects-theme-button", not _is_opener(
        {"tag": "BUTTON", "aria": "Cambiar tema"}, "HOD-101"))
    expect("focus-key-testid-first", _focus_key(
        {"testid": "studio-task-close", "tag": "BUTTON"}) == "studio-task-close")
    expect("nested-dialog-inside-accepts", _dialog_stop_inside(
        {"archiveDialogOpen": True, "inArchiveDialog": True}))
    expect("nested-dialog-panel-stop-rejected", not _dialog_stop_inside(
        {"archiveDialogOpen": True, "inArchiveDialog": False}))
    expect("nested-dialog-closed-rejected", not _dialog_stop_inside(
        {"archiveDialogOpen": False, "inArchiveDialog": False}))
    inh = inherited_edge_flat("detalle", 1440)
    expect("inherited-detalle-found", bool(inh["found"]), str(inh))
    base = baseline_334()
    expect("baseline-334-detalle-3-sizes", sorted(base["cases"].keys()) == [390, 1280, 1440],
           str(sorted(base["cases"].keys())))
    try:
        from PIL import Image
        import numpy as np
        with tempfile.TemporaryDirectory(prefix="hdb339-selftest-") as tmp:
            base_img = np.full((200, 400, 3), (255, 255, 255), dtype=np.uint8)
            base_img[20:40, 20:200] = (23, 34, 57)
            a_p = Path(tmp) / "a.png"
            b_p = Path(tmp) / "b.png"
            shifted = base_img.copy()
            shifted[20:40, 20:200] = (255, 255, 255)
            c_p = Path(tmp) / "c.png"
            Image.fromarray(base_img).save(a_p)
            Image.fromarray(base_img).save(b_p)
            Image.fromarray(shifted).save(c_p)
            ok_same = pixel_compare334(a_p, b_p, (0, 0, 400, 200))
            ok_shift = pixel_compare334(a_p, c_p, (0, 0, 400, 200))
            expect("pixel-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION",
                   str(ok_same.get("pct_over_threshold")))
            expect("pixel-shift-detected", ok_shift["verdict"] == "DIFERENCIA",
                   str(ok_shift.get("pct_over_threshold")))
            d_same = pixel_delta_between(a_p, b_p, (0, 0, 400, 200))
            expect("delta-identical-zero", d_same["pixels_over_32"] == 0 and d_same["byte_identical"],
                   str(d_same))
            d_shift = pixel_delta_between(a_p, c_p, (0, 0, 400, 200))
            expect("delta-shift-detected", d_shift["pixels_over_32"] > 0 and not d_shift["byte_identical"],
                   str(d_shift.get("pixels_over_32")))
    except ImportError as exc:
        print(f"HDB339-SELFTEST pixel-comparator: BLOCKED {exc}")
        failures.append("pixel-comparator-blocked")
    if failures:
        print(f"HDB339-SELFTEST result: FAIL failures={','.join(failures)}")
        return 1
    print("HDB339-SELFTEST result: PASS")
    return 0


def verify_mode(receipt_path: Path) -> int:
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        print(f"HDB339-VERIFY FAIL: cannot read receipt: {exc}")
        return 1
    ok, detail = verify_receipt_object(receipt)
    print(f"HDB339-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
    if not ok:
        return 1
    manifest_path = receipt_path.parent / "reference-manifest.json"
    if manifest_path.is_file():
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        expected = receipt.get("kit", {}).get("unique_references")
        actual_count = manifest.get("unique_references")
        digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
        print(f"HDB339-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
        if actual_count != expected or not digest_ok:
            return 1
    for case in (receipt.get("visual") or {}).get("run2") or []:
        png = receipt_path.parent / f"detalle-{case.get('width')}.png"
        recorded = case.get("candidate_sha256")
        actual = sha256_file(png) if png.is_file() else None
        match = actual == recorded
        print(f"HDB339-VERIFY detalle-{case.get('width')}.png: sha_match={match}")
        if not match:
            return 1
    bo = receipt.get("binario", {}).get("build_once_receipt")
    if isinstance(bo, dict):
        bo_path = receipt_path.parent / "build-once-receipt.json"
        actual = sha256_file(bo_path) if bo_path.is_file() else None
        match = actual == bo.get("sha256")
        print(f"HDB339-VERIFY build-once-receipt.json: sha_match={match}")
        if not match:
            return 1
    print(f"HDB339-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Confined focus-trap harness for the Studio task sheet (HDB-339).")
    parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
    parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB339_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
    parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-339")
    parser.add_argument("--workdir", type=Path, default=None, help="Throwaway seed workdir (default: system temp)")
    parser.add_argument("--keep-workdir", action="store_true")
    parser.add_argument("--strict-product", action="store_true", help="Exit 1 also when the product verdict is FAIL")
    parser.add_argument("--self-test", action="store_true", help="Offline negatives only")
    parser.add_argument("--verify", type=Path, default=None, help="Verify a committed receipt.json")
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()
    if args.verify is not None:
        return verify_mode(args.verify)
    return full_run(args)


if __name__ == "__main__":
    raise SystemExit(main())
