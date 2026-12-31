#!/usr/bin/env python3
"""Escape focus-return evidence harness for the Studio search panel (HDB-340).

HDB-334 measured the defect twice (its own harness and an independent cold
review): the Ctrl+K search panel (HDB-310) opens by keyboard with focus in
the input (18 hits), but closing it with Escape strands
``document.activeElement`` on BODY instead of returning focus to the Search
button that opened it. Patch 0161 corrects the owner, ``closeSearch`` in
``SideNavigation``: it already returned focus to the classic trigger
(HDB-244, patch 0013) and then to the recorded opener (HDB-309, patch
0015), but an opener recorded as ``<body>`` (Ctrl+K pressed with no usable
focus) made ``focus()`` a no-op. Patch 0161 treats a body/disconnected
opener as no opener — the same rule the task sheet's return got in patch
0040 — and falls back to the Studio topbar Search button
(``studio-search-open``). Every close path (Escape, Cerrar, overlay,
result) funnels through ``closeSearch``, so this harness measures each
path on raw ``document.activeElement`` with real key events:

- ``ctrlk_escape_return``: fresh board (focus on BODY), Ctrl+K, Escape;
  the button must hold focus afterwards.
- ``ctrlk_tab_cycle``: Ctrl+K, real Tab presses until the cycle returns to
  the input (the Modal trap), every stop recorded inside the panel, then
  Escape back to the button.
- ``button_keyboard_escape``: Tab to the topbar Search button, Enter,
  Escape back to that same button (the opener path of patches 0013/0015).
- ``close_via_cerrar``: Ctrl+K, Tab to Cerrar, Enter closes to the button.
- ``close_via_overlay``: Ctrl+K, pointer click on the overlay (recorded as
  a pointer path, not keyboard).
- ``close_via_enter_result``: Ctrl+K, type the HOD-101 id, Enter opens the
  result; the panel closes inside the navigation and the task page owns
  focus afterwards (recorded raw, per the source contract).
- ``clear_path_inventory``: DOM inventory of the panel's buttons — there
  is no dedicated clear/close-on-clear control beyond the input's native
  clear pseudo-element, which empties the text without closing.

The historical HDB-316 class ("Ctrl+K did not respond on the HOD board in
that harness") stays UNKNOWN: this harness records its own bounded Ctrl+K
observation in the journeys and closes nothing about that class.

Visual regression is measured, never repainted: the ``buscar`` state is
captured fresh at 1440x900 / 1280x720 / 390x844 in two runs (determinism),
compared against the kit references with the HDB-334 region convention,
and delta-measured against the HDB-334 persisted percentages and
pixel-by-pixel against the HDB-334 run2 PNGs. The HDB-334 buscar verdict
(REQUIERE_REVISION at every size, small pixel budget already over) is
preserved as measured; no inherited verdict is converted either way.

Exit-code contract (mirrors HDB-339, no false successes):

- ``0`` — harness integrity holds (kit references verify, seed/CLI
  agrees, run1/run2 agree, every planned check executed and recorded,
  isolation holds). Product verdicts live in the receipt;
  ``--strict-product`` also exits ``1`` when the HDB-340 product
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
        "item": "Lector de pantalla real (recorrido hablado del panel de búsqueda)",
        "cause": "No speech-capture channel in the headless harness: Orca is installed on this host but driving it over headless Chromium and capturing its utterances programmatically is not available in this environment (same cause declared by HDB-334 and HDB-339).",
        "substitute": "Chromium accessibility tree via CDP Accessibility.getFullAXTree with the panel open plus DOM roles/names/live inventory recorded in journeys; browser recorded as Chromium <version> headless via Playwright.",
        "screen_reader": "NOT_RUN (Orca present, not driven)",
    },
    {
        "item": "Pintura en píxeles del anillo de foco",
        "cause": "Focus visibility is measured at computed-style level (outlineStyle/outlineWidth/boxShadow of document.activeElement on every recorded stop); the painted ring pixels are not segmented per control.",
        "substitute": "getComputedStyle of the focused element recorded per Tab stop in journeys (_focused FOCUS_JS)",
    },
    {
        "item": "Navegador real de usuario fuera de Chromium headless",
        "cause": "Only the Playwright Chromium headless browser of the harness was exercised; no Safari/Firefox or installed-browser run is claimed.",
        "substitute": "Real Ctrl+K/Tab/Enter/Escape key events in Chromium headless (no DOM .focus() shortcuts in the measured sequences; setup only reloads the board)",
    },
    {
        "item": "Clase histórica HDB-316 «Ctrl+K no respondió sobre el tablero de HOD en ese arnés»",
        "cause": "UNKNOWN in HDB-316 and deliberately not closed here: this harness records one bounded Ctrl+K observation (board, this seed, this binary) in journeys.ctrlk_escape_return; either outcome stays bounded to this harness and neither closes nor reopens the historical class.",
        "substitute": "Ctrl+K journeys on the board in this harness (ctrlk_escape_return, ctrlk_tab_cycle)",
    },
    {
        "item": "Revisión independiente en frío (goldfish) del parche 0161",
        "cause": "No independent cold re-review of patch 0161 has run yet; the defect measurement comes from HDB-334's harness and its goldfish review, and the correction is measured here stop by stop.",
        "substitute": "Exact detecting sequence from HDB-334 (Ctrl+K open, focus in input, Escape) plus every other close path re-executed here and recorded on raw document.activeElement",
    },
    {
        "item": "Clic en el botón nativo de limpiar del input de búsqueda",
        "cause": "The type=search native clear is a ::-webkit-search-cancel-button pseudo-element with no DOM handle for a locator click; it also cannot close the panel (it only empties the text).",
        "substitute": "DOM inventory of every button inside the open panel recorded in journeys.clear_path_inventory (only Cerrar exists); Escape after typing is measured in close_via_enter_result's typing setup",
    },
]

RAW_ACTIVE_JS = """() => { const a = document.activeElement; if (!a) return null;
  return {tag: a.tagName, testid: a.getAttribute('data-testid'), id: a.id || null,
    role: a.getAttribute('role'), aria: a.getAttribute('aria-label'),
    text: (a.textContent || a.value || '').trim().slice(0, 80),
    inSearch: Boolean(a.closest && a.closest('.studio-search-panel'))}; }"""


def _raw_active(page: Any) -> dict[str, Any] | None:
    """document.activeElement as the browser reports it (no abstraction)."""
    try:
        return page.evaluate(RAW_ACTIVE_JS)
    except Exception:
        return None


def _is_search_button(raw: dict[str, Any] | None) -> bool:
    """True when the raw active element is the Studio topbar Search button."""
    return bool(raw and raw.get("tag") == "BUTTON"
                and raw.get("testid") == "studio-search-open")


def _tab_until_key(page: Any, needle: str, max_tabs: int = 45) -> dict[str, Any]:
    """Real Tab presses until the focused element's key equals ``needle``."""
    seen: list[str | None] = []
    stops: list[dict[str, Any] | None] = []
    for i in range(max_tabs):
        page.keyboard.press("Tab")
        page.wait_for_timeout(35)
        info = _focused(page)
        stops.append(info)
        key = _focus_key(info)
        seen.append(key)
        if key == needle:
            return {"found": True, "tabs": i + 1, "focused": info,
                    "seen": seen, "stops": stops}
    return {"found": False, "tabs": max_tabs, "focused": _focused(page),
            "seen": seen, "stops": stops}


def pixel_delta_between(before: Path, after: Path,
                        box: tuple[int, int, int, int]) -> dict[str, Any]:
    """Measured delta between two captures of the same state (AC2)."""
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
    """HDB-334 persisted buscar percentages and PNG identities (before)."""
    receipt = json.loads(BASELINE_RECEIPT.read_text(encoding="utf-8"))
    cases = {}
    for case in (receipt.get("visual") or {}).get("run2") or []:
        if case.get("state") == "buscar":
            cases[int(case["width"])] = {
                "pct_over_threshold": case.get("pct_over_threshold"),
                "pixels_over": case.get("pixels_over"),
                "region_pixels": case.get("region_pixels"),
                "verdict": case.get("verdict"),
                "candidate_sha256": case.get("candidate_sha256"),
            }
    pngs = {}
    for width, _height in VIEWPORTS:
        png = BASELINE_PNGS / f"buscar-{width}.png"
        pngs[str(width)] = {
            "file": f"compat/evidence/hdb-334/buscar-{width}.png",
            "sha256": sha256_file(png) if png.is_file() else None,
        }
    return {"receipt": "compat/evidence/hdb-334/receipt.json", "cases": cases, "pngs": pngs}


def _goto_board(page: Any, server: WsServer) -> None:
    page.goto(server.address + "/projects/hod/board")
    page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
    page.wait_for_timeout(900)


def _open_ctrlk(page: Any) -> dict[str, Any]:
    """Real Ctrl+K; records pre-open focus, panel, hits and input focus."""
    pre_open = _raw_active(page)
    page.keyboard.press("Control+k")
    page.wait_for_timeout(900)
    panel_open = page.locator(".studio-search-panel").count() > 0
    hits = page.locator(".studio-search-hit").count() if panel_open else 0
    focused = _focused(page)
    return {
        "pre_open_active_element": pre_open,
        "ctrlk_opened_panel": bool(panel_open),
        "hits_visible": hits,
        "focus_on_open": focused,
        "focus_in_input_on_open": bool(focused and focused.get("inSearch")
                                       and focused.get("testid") == "global-search-input"),
    }


def _escape_close(page: Any) -> dict[str, Any]:
    page.keyboard.press("Escape")
    page.wait_for_timeout(700)
    raw_after = _raw_active(page)
    return {
        "escape_closed_panel": page.locator(".studio-search-panel").count() == 0,
        "focus_after_escape": _focused(page),
        "document_active_element_after_escape": raw_after,
        "focus_returned_to_search_button": _is_search_button(raw_after),
    }


def capture_buscar(browser: Any, server: WsServer, kit_root: Path,
                   runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
    """Fresh buscar captures (Ctrl+K opener, as HDB-334) x3 sizes."""
    cases: list[dict[str, Any]] = []
    outdir = runs_dir / run_label
    outdir.mkdir(parents=True, exist_ok=True)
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
        _goto_board(page, server)
        page.keyboard.press("Control+k")
        page.wait_for_selector(".studio-search-panel", timeout=15000)
        page.wait_for_selector(".studio-search-hit", timeout=15000)
        page.wait_for_timeout(700)
        page.evaluate("document.fonts.ready")
        shot = outdir / f"buscar-{width}.png"
        page.screenshot(path=str(shot), animations="disabled")
        reference = kit_root / "referencia" / "pantallas" / f"buscar-{width}.png"
        box = region_box("buscar", width, height)
        pixels = pixel_compare334(reference, shot, box)
        inherited = inherited_edge_flat("buscar", width)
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
            "state": "buscar", "width": width, "height": height,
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


def keyboard_journeys(browser: Any, server: WsServer,
                      allocated: dict[str, Any]) -> dict[str, Any]:
    aid = str(allocated["HOD-101"])
    page_errors: list[str] = []
    ctx = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
                              timezone_id="Europe/Madrid", color_scheme="light")
    ctx.add_init_script(
        "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
        "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}")
    out: dict[str, Any] = {}

    # A. The detecting sequence: Ctrl+K from BODY, Escape back to Buscar.
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"ctrlk_escape: {exc}"))
    _goto_board(page, server)
    opened = _open_ctrlk(page)
    ax_open = _ax_summary(page) if opened["ctrlk_opened_panel"] else None
    esc = _escape_close(page) if opened["ctrlk_opened_panel"] else {}
    out["ctrlk_escape_return"] = {
        **opened, **esc, "ax_tree_panel_open": ax_open,
        "result": "PASS" if (opened["ctrlk_opened_panel"] and opened["focus_in_input_on_open"]
                             and esc.get("escape_closed_panel")
                             and esc.get("focus_returned_to_search_button")) else "FAIL",
        "note": "Bounded to this harness; the HDB-316 historical class stays UNKNOWN (see NOT_RUN).",
    }
    page.close()

    # B. Tab cycle inside the panel back to the input, then Escape.
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"ctrlk_tab: {exc}"))
    _goto_board(page, server)
    opened_b = _open_ctrlk(page)
    cycle = _tab_until_key(page, "global-search-input") if opened_b["ctrlk_opened_panel"] else {"found": False, "tabs": 0, "seen": [], "stops": []}
    stops_in = [bool(s and s.get("inSearch")) for s in cycle.get("stops") or []]
    esc_b = _escape_close(page) if opened_b["ctrlk_opened_panel"] else {}
    out["ctrlk_tab_cycle"] = {
        **opened_b,
        "tab_cycle_found_input_again": bool(cycle.get("found")),
        "tab_presses_to_return_to_input": cycle.get("tabs"),
        "tab_keys": cycle.get("seen"),
        "tab_stops": cycle.get("stops"),
        "tab_stops_all_in_search": bool(stops_in) and all(stops_in),
        **esc_b,
        "result": "PASS" if (opened_b["ctrlk_opened_panel"] and cycle.get("found")
                             and stops_in and all(stops_in)
                             and esc_b.get("escape_closed_panel")
                             and esc_b.get("focus_returned_to_search_button")) else "FAIL",
    }
    page.close()

    # C. Open from the topbar Search button by keyboard; Escape returns there.
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"button_keyboard: {exc}"))
    _goto_board(page, server)
    reached = _tab_until(page, "testid", "studio-search-open")
    opened_c = False
    focus_c = None
    if reached["found"]:
        page.keyboard.press("Enter")
        page.wait_for_timeout(900)
        opened_c = page.locator(".studio-search-panel").count() > 0
        focus_c = _focused(page)
    esc_c = _escape_close(page) if opened_c else {}
    out["button_keyboard_escape"] = {
        "reached_search_button_by_tab": bool(reached["found"]),
        "tabs_to_search_button": reached["tabs"],
        "search_button_focus_before_enter": reached.get("focused"),
        "opened_panel": bool(opened_c),
        "focus_in_input_on_open": bool(focus_c and focus_c.get("inSearch")
                                       and focus_c.get("testid") == "global-search-input"),
        **esc_c,
        "result": "PASS" if (reached["found"] and opened_c
                             and esc_c.get("escape_closed_panel")
                             and esc_c.get("focus_returned_to_search_button")) else "FAIL",
    }
    page.close()

    # D. Close via the Cerrar button activated by keyboard (Tab + Enter).
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"cerrar: {exc}"))
    _goto_board(page, server)
    opened_d = _open_ctrlk(page)
    reached_close = _tab_until(page, "aria_prefix", "Cerrar") if opened_d["ctrlk_opened_panel"] else {"found": False, "tabs": 0, "focused": None}
    closed_d = False
    raw_d = None
    if reached_close["found"]:
        page.keyboard.press("Enter")
        page.wait_for_timeout(700)
        closed_d = page.locator(".studio-search-panel").count() == 0
        raw_d = _raw_active(page)
    out["close_via_cerrar"] = {
        **opened_d,
        "reached_cerrar_by_tab": bool(reached_close["found"]),
        "tabs_to_cerrar": reached_close["tabs"],
        "cerrar_focused": reached_close.get("focused"),
        "enter_closed_panel": bool(closed_d),
        "document_active_element_after_cerrar": raw_d,
        "focus_returned_to_search_button": _is_search_button(raw_d),
        "result": "PASS" if (opened_d["ctrlk_opened_panel"] and reached_close["found"]
                             and closed_d and _is_search_button(raw_d)) else "FAIL",
    }
    page.close()

    # E. Close via overlay click (pointer path, recorded as such).
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"overlay: {exc}"))
    _goto_board(page, server)
    opened_e = _open_ctrlk(page)
    closed_e = False
    raw_e = None
    if opened_e["ctrlk_opened_panel"]:
        page.mouse.click(40, 450)
        page.wait_for_timeout(700)
        closed_e = page.locator(".studio-search-panel").count() == 0
        raw_e = _raw_active(page)
    out["close_via_overlay"] = {
        **opened_e,
        "overlay_click_closed_panel": bool(closed_e),
        "document_active_element_after_overlay": raw_e,
        "focus_returned_to_search_button": _is_search_button(raw_e),
        "result": "PASS" if (opened_e["ctrlk_opened_panel"] and closed_e
                             and _is_search_button(raw_e)) else "FAIL",
        "note": "Pointer path (mouse click on the overlay at 40,450); keyboard paths are the other journeys.",
    }
    page.close()

    # F. Close by opening a result with Enter (navigation owns focus after).
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"enter_result: {exc}"))
    _goto_board(page, server)
    opened_f = _open_ctrlk(page)
    url_before = page.url
    result_opened = False
    raw_f = None
    if opened_f["ctrlk_opened_panel"]:
        page.keyboard.type(aid)
        page.wait_for_timeout(1500)
        try:
            page.wait_for_selector('.studio-search-panel [role="listbox"] a[href]', timeout=8000)
        except Exception:
            pass
        page.keyboard.press("Enter")
        page.wait_for_timeout(1800)
        result_opened = page.locator(".studio-search-panel").count() == 0 and page.url != url_before
        raw_f = _raw_active(page)
    out["close_via_enter_result"] = {
        **opened_f,
        "typed_query": aid,
        "url_before_enter": url_before,
        "url_after_enter": page.url,
        "entered_result_closed_panel_and_navigated": bool(result_opened),
        "document_active_element_after_enter": raw_f,
        "result": "PASS" if (opened_f["ctrlk_opened_panel"] and result_opened) else "FAIL",
        "note": "Enter clicks the chosen result: the panel closes inside the navigation and the task page owns focus afterwards (source contract in SearchDialog), so the raw active element is recorded as observed, without a button-return requirement for this path.",
    }
    page.close()

    # G. Clear-path inventory: every button inside the open panel.
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"inventory: {exc}"))
    _goto_board(page, server)
    opened_g = _open_ctrlk(page)
    inventory = None
    if opened_g["ctrlk_opened_panel"]:
        inventory = page.evaluate("""() => {
          const p = document.querySelector('.studio-search-panel');
          if (!p) return null;
          return Array.from(p.querySelectorAll('button')).map(b => ({
            text: (b.textContent || '').trim().slice(0, 40),
            aria: b.getAttribute('aria-label'),
            testid: b.getAttribute('data-testid'),
            type: b.getAttribute('type')}));
        }""")
    has_clear = bool(inventory and any(((b.get("aria") or "") + " " + (b.get("text") or "")).lower().find("limpiar") >= 0
                                       or "clear" in ((b.get("aria") or "") + " " + (b.get("text") or "")).lower()
                                       for b in inventory))
    out["clear_path_inventory"] = {
        **opened_g,
        "panel_buttons": inventory,
        "has_dedicated_clear_button": has_clear,
        "result": "PASS" if inventory is not None else "FAIL",
        "note": "No dedicated Limpiar button exists in the panel beyond Cerrar; the input's native search-clear pseudo-element empties the text without closing (NOT_RUN for its click). Every real close path funnels through closeSearch.",
    }
    page.close()
    ctx.close()
    out["page_errors"] = page_errors
    return out


def default_binary() -> Path | None:
    return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
    proc = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "status", "--porcelain"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False)
    raw = proc.stdout if proc.returncode == 0 else ""
    lines = [line for line in raw.splitlines() if "compat/evidence/hdb-340" not in line]
    return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary or default_binary()
    kit_root: Path = args.kit
    if not binary or not Path(binary).is_file():
        print("HDB340 BLOCKED: release binary not found (build it or pass --binary)")
        return 2
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB340 BLOCKED: kit not found at {kit_root} (pass --kit)")
        return 2
    try:
        from playwright.sync_api import sync_playwright  # noqa: F401
    except Exception as exc:  # noqa: BLE001
        print(f"HDB340 BLOCKED: playwright unavailable: {exc}")
        return 2
    integrity_failures: list[str] = []
    out_dir: Path = args.out
    out_dir.mkdir(parents=True, exist_ok=True)
    if args.workdir:
        work_root = Path(args.workdir)
        work_root.mkdir(parents=True, exist_ok=True)
    else:
        work_root = Path(tempfile.mkdtemp(prefix="hdb340-"))
    receipt: dict[str, Any] = {
        "tarea": "HDB-340",
        "alcance": "Devolver el foco al boton Buscar al cerrar el panel de busqueda con Escape (y por las demas vias de cierre) cuando el panel se abre por Ctrl+K sin abridor usable, verificado por teclado real sobre document.activeElement con la secuencia exacta que detecto el defecto en HDB-334; sin regresion visual en buscar a 1440x900/1280x720/390x844 frente a la evidencia de HDB-334 (delta medido, ningun veredicto heredado convertido en PASS ni viceversa); la clase historica de HDB-316 sigue UNKNOWN y acotada a la observacion de este arnes",
        "metodo": {
            "ctrlk_escape_return": "fresh board page (pre-open activeElement recorded), real Control+k, focus must be the global-search-input inside .studio-search-panel, real Escape; panel gone and raw document.activeElement must be the BUTTON [data-testid=studio-search-open] (aria Buscar). This is the exact HDB-334 detecting sequence.",
            "ctrlk_tab_cycle": "fresh Ctrl+K open; real Tab presses until the cycle returns to global-search-input (Modal trap), every stop recorded with _focused (inSearch flag); Escape back to the Search button. Tab stops are recorded as observed: the panel's own cycle (Cerrar, input, section hits) is the pre-existing Modal trap, not a new one added by patch 0161.",
            "button_keyboard_escape": "Tab (no pointer) to the topbar Search button, Enter opens the panel, Escape returns focus to that same button (the opener path of patches 0013/0015, unchanged by 0161).",
            "close_via_cerrar": "Ctrl+K open; Tab to the Cerrar button (aria-label Cerrar); Enter closes; raw activeElement must be the Search button.",
            "close_via_overlay": "Ctrl+K open; pointer click on the overlay (40,450) closes; raw activeElement recorded (pointer path, declared as such).",
            "close_via_enter_result": "Ctrl+K open; type the allocated HOD-101 id; Enter clicks the chosen result, closing the panel inside the navigation; the task page owns focus afterwards (SearchDialog source contract), recorded raw without a button requirement.",
            "clear_path_inventory": "DOM inventory of every <button> inside the open panel: no dedicated Limpiar/close-on-clear control exists (native input clear pseudo-element empties text only, NOT_RUN for its click). All real close paths funnel through SideNavigation.closeSearch, the single owner patched by 0161.",
            "fix_pattern_reused": "closeSearch (patch 0013 searchTriggerRef, patch 0015 searchOpenerRef) + the body-counts-as-no-opener rule of patch 0040 (task sheet return via TaskPageLayer); fallback target [data-testid=studio-search-open] is the HDB-310 topbar button. The Modal's own previouslyFocused restore (BODY) stays a no-op on the Ctrl+K-from-BODY path, so the closeSearch focus stands; trigger and real-opener priority are unchanged.",
            "visual": "fresh buscar captures x3 sizes in 2 runs (determinism), kit-reference pixel budget (max RGB diff > 32, <= 1%) in the HDB-334 region (x=[234,W) desktop / x=[0,W) mobile, y=[0,H)); edges/flats inherited declared from HDB-310 receipt, never repainted",
            "visual_delta_vs_hdb334": "per-size pixel delta between the fresh run2 PNG and the persisted HDB-334 run2 PNG in the same region, plus pct_over_threshold delta in percentage points against the HDB-334 receipt; inherited buscar verdicts are preserved as measured",
            "verdict_separation": "harness_integrity = plan executed completely (kit, seed/CLI, determinism, isolation, no harness/page errors); HDB-340 product verdict = every close journey PASS + no visual worsening vs the HDB-334 baseline. The HDB-316 historical class stays UNKNOWN regardless of this harness's bounded Ctrl+K observation.",
            "screen_reader_substitute": "CDP Accessibility.getFullAXTree summary with the panel open + DOM roles/names; real SR NOT_RUN (see not_run)",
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
        bo_env = os.environ.get("HDB340_BUILD_ONCE", "")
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
            integrity_failures.append("build-once receipt not provided (HDB340_BUILD_ONCE)")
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
            return run_dir / id_map["projects"][ "HOD"]["dir"]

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
                run1_cases = capture_buscar(browser, server1, kit_root, runs_dir, "run1")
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
                run2_cases = capture_buscar(browser, server2, kit_root, runs_dir, "run2")
                journeys = keyboard_journeys(browser, server2, allocated)
            server2.stop()
            browser.close()
            for case in run2_cases:
                src = Path(case["candidate"])
                if src.is_file():
                    shutil.copy2(src, out_dir / src.name)
        receipt["seed"]["conditions"] = {
            "dependency_alignment": "applied globally as in HDB-334 (flujo/relaciones need HOD-101->ND-101; harmless for buscar, kept for capture comparability)",
            "placeholder_alignment": "105 R9-01 placeholders removed from lab copies only (all owners' discipline; the dimmed board behind the panel must match the HDB-334 capture condition)",
            "review_preview": "not minted: the buscar capture shows only the board behind the overlay, never the task sheet (HDB-334 minted it for detalle only)",
        }
        receipt["seed"]["placeholder_alignment"] = {"run1": alignment_run1, "run2": alignment_run2}
        receipt["seed"]["dependency_alignment"] = {"run1": dep_alignment_run1, "run2": dep_alignment_run2}
        receipt["seed_cli"] = {"run1": {k: cli_run1.get(k) for k in ("checked", "mismatches") if k in cli_run1},
                               "run2": {k: cli_run2.get(k) for k in ("checked", "mismatches") if k in cli_run2}}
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
            before_png = BASELINE_PNGS / f"buscar-{width}.png"
            after_png = out_dir / f"buscar-{width}.png"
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
                "edge_max_delta_inherited_hdb310": case.get("edge_max_delta_inherited"),
                "flat_max_delta_inherited_hdb310": case.get("flat_max_delta_inherited"),
            }
        visual_no_worsening = bool(run2_cases) and all(
            (d.get("pct_delta_pp_vs_hdb334") is not None and d["pct_delta_pp_vs_hdb334"] <= 0.05)
            and d.get("fresh_verdict") == d.get("hdb334_verdict")
            for d in delta_vs_334.values())
        receipt["visual"] = {"run1": run1_cases, "run2": run2_cases,
                             "persisted_run": "run2",
                             "run1_note": "run1 PNGs not persisted; per-case candidate_sha256 recorded for both runs",
                             "determinism": determinism,
                             "delta_vs_hdb334": delta_vs_334,
                             "no_worsening_vs_hdb334": visual_no_worsening,
                             "inherited_visual_verdict": "REQUIERE_REVISION with a small over-budget percentage in HDB-334 (buscar run2: 0.43/0.462/0.01 pp); preserved unchanged, never repainted as PASS or converted to DIFERENCIA"}
        receipt["journeys"] = journeys
        if journeys.get("page_errors"):
            integrity_failures.append(f"page errors during journeys: {journeys['page_errors'][:6]}")
        journey_keys = ("ctrlk_escape_return", "ctrlk_tab_cycle", "button_keyboard_escape",
                        "close_via_cerrar", "close_via_overlay", "close_via_enter_result",
                        "clear_path_inventory")
        keyboard_pass = all((journeys.get(k) or {}).get("result") == "PASS" for k in journey_keys)
        receipt["keyboard_pass"] = keyboard_pass
        receipt["not_run"] = NOT_RUN
        product_pass = bool(keyboard_pass and visual_no_worsening
                            and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
                            and len(run1_cases) == 3 and len(run2_cases) == 3)
        receipt["verdict"] = "PASS" if product_pass else "FAIL"
        receipt["verdict_detail"] = (
            "HDB-340 ACs met: Ctrl+K opens the panel with focus in the input and Escape returns raw document.activeElement to the studio-search-open button (the HDB-334 detecting sequence, bound to this harness only); Tab cycles inside the panel back to the input and Escape still returns to the button; the button-opener (patch 0015), Cerrar and overlay close paths also return to the button on raw activeElement, and Enter-on-result closes inside the navigation with focus recorded as observed; no dedicated clear/close-on-clear control exists (inventory recorded); buscar visual percentages unchanged vs HDB-334 within 0.05pp with verdicts preserved (delta measured per size). The HDB-316 historical class remains UNKNOWN."
            if product_pass else
            "HDB-340 product FAIL: see journeys.*_return / journeys.ctrlk_tab_cycle / journeys.close_via_* results and visual.delta_vs_hdb334; inherited verdicts are never repainted.")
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
    receipt = json.loads(json.dumps(receipt, ensure_ascii=False))
    receipt["receipt_sha256"] = receipt_digest(receipt)
    receipt_path = out_dir / "receipt.json"
    receipt_path.write_text(json.dumps(receipt, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    for case in receipt.get("visual", {}).get("run2", []):
        print(f"HDB340 visual buscar {case.get('width')}: {case.get('verdict')} pct={case.get('pct_over_threshold')}")
    jj = receipt.get("journeys") or {}
    print(f"HDB340 journeys ctrlk_escape_return: {(jj.get('ctrlk_escape_return') or {}).get('result')} ctrlk_tab_cycle: {(jj.get('ctrlk_tab_cycle') or {}).get('result')} button_keyboard_escape: {(jj.get('button_keyboard_escape') or {}).get('result')} close_via_cerrar: {(jj.get('close_via_cerrar') or {}).get('result')} close_via_overlay: {(jj.get('close_via_overlay') or {}).get('result')} close_via_enter_result: {(jj.get('close_via_enter_result') or {}).get('result')} clear_path_inventory: {(jj.get('clear_path_inventory') or {}).get('result')}")
    print(f"HDB340 product verdict: {receipt.get('verdict')}")
    print(f"HDB340 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
    print(f"HDB340 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
    if integrity_failures:
        return 1
    if args.strict_product and receipt.get("verdict") != "PASS":
        return 1
    return 0


def self_test() -> int:
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB340-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
        if not ok:
            failures.append(name)

    genuine = {"tarea": "HDB-340", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
    genuine["receipt_sha256"] = receipt_digest(genuine)
    ok_genuine, _ = verify_receipt_object(genuine)
    expect("genuine-receipt-verifies", ok_genuine)
    ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
    expect("forged-receipt-detected", not ok_forged, detail)
    expect("region-desktop", region_box("buscar", 1440, 900) == (234, 0, 1440, 900))
    expect("region-mobile", region_box("buscar", 390, 844) == (0, 0, 390, 844))
    expect("edge-tolerances", edge_tolerance(1440) == 4.0 and edge_tolerance(390) == 6.0)
    expect("search-button-accepted", _is_search_button(
        {"tag": "BUTTON", "testid": "studio-search-open", "aria": "Buscar"}))
    expect("search-button-rejects-body", not _is_search_button(
        {"tag": "BODY", "testid": None, "aria": None}))
    expect("search-button-rejects-other-button", not _is_search_button(
        {"tag": "BUTTON", "testid": None, "aria": "Deshacer"}))
    expect("search-button-rejects-input", not _is_search_button(
        {"tag": "INPUT", "testid": "global-search-open", "aria": "Buscar"}))
    expect("focus-key-testid-first", _focus_key(
        {"testid": "global-search-input", "tag": "INPUT"}) == "global-search-input")
    inh = inherited_edge_flat("buscar", 1440)
    expect("inherited-buscar-found", bool(inh["found"]), str(inh))
    base = baseline_334()
    expect("baseline-334-buscar-3-sizes", sorted(base["cases"].keys()) == [390, 1280, 1440],
           str(sorted(base["cases"].keys())))
    try:
        from PIL import Image
        import numpy as np
        with tempfile.TemporaryDirectory(prefix="hdb340-selftest-") as tmp:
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
        print(f"HDB340-SELFTEST pixel-comparator: BLOCKED {exc}")
        failures.append("pixel-comparator-blocked")
    if failures:
        print(f"HDB340-SELFTEST result: FAIL failures={','.join(failures)}")
        return 1
    print("HDB340-SELFTEST result: PASS")
    return 0


def verify_mode(receipt_path: Path) -> int:
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        print(f"HDB340-VERIFY FAIL: cannot read receipt: {exc}")
        return 1
    ok, detail = verify_receipt_object(receipt)
    print(f"HDB340-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
    if not ok:
        return 1
    manifest_path = receipt_path.parent / "reference-manifest.json"
    if manifest_path.is_file():
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        expected = receipt.get("kit", {}).get("unique_references")
        actual_count = manifest.get("unique_references")
        digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
        print(f"HDB340-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
        if actual_count != expected or not digest_ok:
            return 1
    for case in (receipt.get("visual") or {}).get("run2") or []:
        png = receipt_path.parent / f"buscar-{case.get('width')}.png"
        recorded = case.get("candidate_sha256")
        actual = sha256_file(png) if png.is_file() else None
        match = actual == recorded
        print(f"HDB340-VERIFY buscar-{case.get('width')}.png: sha_match={match}")
        if not match:
            return 1
    bo = receipt.get("binario", {}).get("build_once_receipt")
    if isinstance(bo, dict):
        bo_path = receipt_path.parent / "build-once-receipt.json"
        actual = sha256_file(bo_path) if bo_path.is_file() else None
        match = actual == bo.get("sha256")
        print(f"HDB340-VERIFY build-once-receipt.json: sha_match={match}")
        if not match:
            return 1
    print(f"HDB340-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Confined Escape focus-return harness for the Studio search panel (HDB-340).")
    parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
    parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB340_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
    parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-340")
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

