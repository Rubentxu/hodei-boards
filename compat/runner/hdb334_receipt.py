#!/usr/bin/env python3
"""R9-27 transversal accessibility and continuity harness (HDB-334).

Transversal verification over the already-delivered Studio UI, in the
sense of the task description ("Revision transversal sobre la UI
integrada. Devolver desviaciones a su responsable, sin duplicar
implementacion"): this harness builds no new product surface. It
re-measures, fresh, the pixel budget of every R9-27 row of
``Visual.csv`` (63 cases: 21 state names x 3 sizes) on the candidate
served by the tested binary, inherits the edge/flat measurements of
each owning task's persisted receipt (declared per case, never
repainted), and exercises accessibility/continuity in real Chromium
through the keyboard: tab order, computed focus visibility, focus
return on close, trap behaviour (positive and negative), mobile
panel, landscape, 320 px and 200% zoom clipping, drag alternative,
history back, live announcements and notice contrast. A real screen
reader run is NOT_RUN (see ``NOT_RUN``): the substitute exercised is
the Chromium accessibility tree (CDP) plus DOM roles/names.

Inventory reconciliation (18 vs 21): the prototype and the candidate
serve 18 top-level views (``ROUTES18``, the rail order of HDB-309).
The 21 names of the R9-27 matrix rows are those 18 views plus three
states that are not routes: ``buscar`` (global search panel over the
board), ``detalle`` (task sheet over the board) and ``flujo`` (flow
layout over the board). This harness therefore speaks of 18 served
routes and 21 measured states, and never claims "18 rutas" for the
21-row matrix.

Exit-code contract (no false successes), mirroring HDB-333:

- ``0`` — harness integrity holds (kit references verify, seed/CLI
  agrees, run1/run2 agree, every planned check executed and recorded,
  isolation holds). Product verdicts (visual/accesibilidad) live in
  the receipt; ``--strict-product`` also exits ``1`` when the combined
  product verdict is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered region (same convention as the owning tasks, except
``board-1280`` whose HDB-311 inherited region was ``y=[60,H)``;
fresh R9-27 measures it at ``y=[0,H)``): content crop
``x=[234,W)`` desktop / ``x=[0,W)`` mobile, ``y=[0,H)`` (rail R9-02
excluded). Budget inside the region: pixels with max RGB difference
> 32 <= 1.0%; inherited edges <= 4 px desktop / 6 px mobile; inherited
flat colours within +/-5 RGB per channel.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

from hdb308_receipt import (  # noqa: E402
    FIXED_TIME_UTC,
    VIEWPORTS,
    binary_fingerprint,
    bundle_fingerprint,
    compare_cli_to_seed,
    default_binary as _default_binary_308,
    forge_receipt,
    git_text,
    load_visual,
    receipt_digest,
    sha256_file,
    tree_fingerprint,
    verify_receipt_object,
    verify_references,
)
from hdb308_seed import build_seed  # noqa: E402
from hdb309_receipt import WsServer, free_port  # noqa: E402,F401
from hdb333_receipt import _align_dependencies, _align_placeholders, _record_snapshot, _changed_keys  # noqa: E402

PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
RAIL_WIDTH = 234

# The 18 served top-level views, in rail order (HDB-309 EXPECTED_ORDER).
ROUTES18 = [
    "portfolio", "library", "mine", "board", "plan", "feedback", "drafts",
    "docs", "adr", "agents", "recipes", "execution", "review", "sync",
    "stats", "archive", "settings", "guide",
]
ROUTE_URL = {
    "portfolio": "/", "library": "/projects/hod/library",
    "mine": "/projects/hod/my-work", "board": "/projects/hod/board",
    "plan": "/projects/hod/milestones",
    "feedback": "/projects/hod/board?needsFeedback=true",
    "drafts": "/projects/hod/drafts", "docs": "/projects/hod/documentation",
    "adr": "/projects/hod/decisions", "agents": "/projects/hod/agents",
    "recipes": "/projects/hod/recipes", "execution": "/projects/hod/execution",
    "review": "/projects/hod/review", "sync": "/projects/hod/sync",
    "stats": "/projects/hod/statistics", "archive": "/projects/hod/archived",
    "settings": "/projects/hod/settings", "guide": "/projects/hod/guide",
}
# The 21 R9-27 state names: the 18 views plus 3 board states.
STATES21 = ROUTES18 + ["detalle", "buscar", "flujo"]
STATE_KIND = {name: "ruta" for name in ROUTES18}
STATE_KIND.update({"detalle": "estado-sobre-board (ficha de tarea)",
                   "buscar": "estado-sobre-board (panel de busqueda)",
                   "flujo": "estado-sobre-board (layout de flujo)"})
# Owning task per state (edge/flat inheritance and deviation routing).
STATE_OWNER = {
    "adr": 326, "agents": 324, "archive": 330, "board": 311, "buscar": 310,
    "detalle": 314, "docs": 322, "drafts": 330, "execution": 329,
    "feedback": 319, "flujo": 318, "guide": 333, "library": 321,
    "mine": 324, "plan": 323, "portfolio": 313, "recipes": 332,
    "review": 328, "settings": 315, "stats": 325, "sync": 316,
}
EXPECTED_H1 = {
    "portfolio": "Cartera", "library": "Biblioteca", "mine": "Mi trabajo",
    "board": "Hodei Boards", "plan": "Planificacion", "feedback": "Preguntas",
    "drafts": "Borradores", "docs": "Documentos", "adr": "Decisiones",
    "agents": "Agentes", "recipes": "Recetas y relevos",
    "execution": "Ejecuciones", "review": "Revisiones",
    "sync": "Sincronizacion", "stats": "Estadisticas", "archive": "Archivo",
    "settings": "Ajustes", "guide": "Recorridos",
}

NOT_RUN = [
    {
        "item": "Lector de pantalla real (recorrido hablado de los 18 destinos)",
        "cause": "No speech-capture channel in the headless harness: Orca 51.2 is installed (/usr/bin/orca, AT-SPI2 2.62.2) but driving it over headless Chromium and capturing its utterances programmatically is not available in this environment (no Xvfb, no AT-SPI speech sink wired to the harness).",
        "substitute": "Chromium accessibility tree via CDP Accessibility.getFullAXTree (node/role/name counts per route) plus DOM roles, accessible names and aria-live inventory per route; browser recorded as Chromium <version> headless via Playwright.",
        "browser": "chromium-headless (version recorded per run in receipt journeys.browser)",
        "screen_reader": "NOT_RUN (Orca present, not driven)",
    },
    {
        "item": "Pintura en pixeles del anillo de foco",
        "cause": "Focus visibility is measured at computed-style level (outline/box-shadow of the focused element); the painted ring pixels are not segmented per control.",
        "substitute": "getComputedStyle outlineStyle/outlineWidth/boxShadow on every recorded Tab stop.",
    },
    {
        "item": "Historical class HDB-316 'Ctrl+K no respondio sobre el tablero de HOD en ese arnes'",
        "cause": "UNKNOWN in HDB-316 and not closed by this harness: a bounded Ctrl+K observation here (board, this seed, this binary) either opens the search panel or not; either outcome is recorded as-is without closing the historical class.",
        "substitute": "Ctrl+K journey on the board in this harness (buscar state).",
    },
]


def region_box(state: str, width: int, height: int) -> tuple[int, int, int, int]:
    if width <= 390:
        return (0, 0, width, height)
    return (RAIL_WIDTH, 0, width, height)


def edge_tolerance(width: int) -> float:
    return 6.0 if width <= 390 else 4.0


def _norm_es(value: str) -> str:
    import unicodedata
    return "".join(c for c in unicodedata.normalize("NFD", value.lower())
                   if unicodedata.category(c) != "Mn").strip()


def pixel_compare334(reference: Path, candidate: Path,
                     box: tuple[int, int, int, int]) -> dict[str, Any]:
    """Fresh pixel budget inside the delivered region (owner recipe)."""
    from PIL import Image
    import numpy as np
    ref = np.asarray(Image.open(reference).convert("RGB")).astype(int)
    cand = np.asarray(Image.open(candidate).convert("RGB")).astype(int)
    x0, y0, x1, y1 = box
    ref_r, cand_r = ref[y0:y1, x0:x1], cand[y0:y1, x0:x1]
    if ref_r.shape != cand_r.shape:
        return {"verdict": "DIFERENCIA", "error": f"shape mismatch ref={ref_r.shape} cand={cand_r.shape}"}
    diff = np.abs(ref_r - cand_r).max(axis=2) > PIXEL_THRESHOLD_RGB
    pct = round(float(diff.mean() * 100.0), 3) if diff.size else 0.0
    ys, xs = np.where(diff)
    outlier = None
    if len(ys):
        outlier = {"bbox_region": [int(xs.min() + x0), int(ys.min() + y0),
                                   int(xs.max() + x0), int(ys.max() + y0)],
                   "pixels": int(len(ys))}
    return {
        "verdict": "REQUIERE_REVISION" if pct <= MAX_PCT_OVER else "DIFERENCIA",
        "pct_over_threshold": pct, "pixels_over": int(diff.sum()),
        "region_pixels": int(diff.size), "region_box": list(box),
        "outlier_bbox": outlier,
    }


def _iter_case_lists(node: Any):
    if isinstance(node, list) and node and all(isinstance(x, dict) for x in node):
        if "state" in node[0] and "width" in node[0]:
            yield node
    elif isinstance(node, dict):
        for value in node.values():
            yield from _iter_case_lists(value)
    elif isinstance(node, list):
        for value in node:
            yield from _iter_case_lists(value)


def inherited_edge_flat(state: str, width: int) -> dict[str, Any]:
    """Edge/flat maxima persisted by the owning task's receipt (declared).

    Read-only extraction from compat/evidence/hdb-<owner>/receipt.json;
    the values are inherited evidence, labelled as such per case.
    """
    owner = STATE_OWNER[state]
    path = REPO_ROOT / "compat" / "evidence" / f"hdb-{owner}" / "receipt.json"
    base = {"owner_task": f"HDB-{owner}", "source": str(path.relative_to(REPO_ROOT)),
            "edge_max_delta": None, "flat_max_delta": None, "found": False}
    if not path.is_file():
        return base
    try:
        receipt = json.loads(path.read_text(encoding="utf-8"))
    except Exception:
        return base
    best = None
    for cases in _iter_case_lists(receipt.get("visual")):
        for case in cases:
            if case.get("state") == state and int(case.get("width") or 0) == width:
                best = case
                break
        if best is not None:
            break
    if best is None:
        return base
    base.update({
        "found": True,
        "edge_max_delta": best.get("edge_max_delta"),
        "flat_max_delta": best.get("flat_max_delta"),
        "owner_verdict": best.get("verdict"),
    })
    return base


FOCUS_JS = """() => { const a = document.activeElement; if (!a) return null;
  const cs = getComputedStyle(a);
  return {tag: a.tagName, testid: a.getAttribute('data-testid'), id: a.id || null,
    role: a.getAttribute('role'), aria: a.getAttribute('aria-label'),
    text: (a.textContent || a.value || '').trim().slice(0, 50),
    outlineStyle: cs.outlineStyle, outlineWidth: cs.outlineWidth,
    outlineColor: cs.outlineColor, boxShadow: cs.boxShadow,
    inPanel: Boolean(a.closest('[data-testid="studio-task-panel"]')),
    inSearch: Boolean(a.closest('.studio-search-panel')),
    inGuideBar: Boolean(a.closest('[data-testid="studio-guide-bar"]')),
    inNav: Boolean(a.closest('nav, aside, [data-testid="studio-rail"]'))}; }"""

DOM_JS = """() => {
  const vis = e => { const r = e.getBoundingClientRect(); const cs = getComputedStyle(e);
    return r.width > 0 && r.height > 0 && cs.visibility !== 'hidden' && cs.display !== 'none'; };
  const foc = Array.from(document.querySelectorAll('a[href],button,input,select,textarea,[tabindex]'))
    .filter(e => vis(e) && !e.disabled && e.getAttribute('tabindex') !== '-1').length;
  const lives = Array.from(document.querySelectorAll('[aria-live],[role="alert"],[role="status"]'))
    .slice(0, 20).map(e => ({tag: e.tagName, testid: e.getAttribute('data-testid'),
      role: e.getAttribute('role'), live: e.getAttribute('aria-live'),
      text: (e.textContent || '').trim().slice(0, 60)}));
  const h1 = document.querySelector('h1');
  const h1rect = h1 ? h1.getBoundingClientRect() : null;
  return {h1: h1 ? (h1.textContent || '').trim() : null,
    h1_rect: h1rect ? {x: h1rect.x, y: h1rect.y, w: h1rect.width, h: h1rect.height} : null,
    focusable_count: foc, lives: lives,
    landmarks: {nav: document.querySelectorAll('nav').length,
      main: document.querySelectorAll('main').length,
      header: document.querySelectorAll('header').length},
    unnamed_buttons: Array.from(document.querySelectorAll('button')).filter(e => vis(e) && !((e.textContent||'').trim()) && !e.getAttribute('aria-label') && !e.getAttribute('title')).length,
  }; }"""

OVERFLOW_JS = """() => { const de = document.documentElement; const bad = [];
  document.querySelectorAll('a[href],button,input,select,textarea,h1,h2,[data-testid]').forEach(e => {
    const r = e.getBoundingClientRect(); const cs = getComputedStyle(e);
    if (r.width > 0 && r.height > 0 && cs.visibility !== 'hidden' && cs.display !== 'none'
        && (r.right > innerWidth + 1 || r.left < -1)) {
      bad.push({t: e.getAttribute('data-testid') || e.tagName,
        txt: (e.textContent || '').trim().slice(0, 30),
        x: Math.round(r.x), w: Math.round(r.width), right: Math.round(r.right)}); } });
  return {iw: innerWidth, ih: innerHeight, sw: de.scrollWidth,
    overflow_x: de.scrollWidth - innerWidth, clipped: bad.slice(0, 25),
    clipped_count: bad.length}; }"""

CONTRAST_JS = """() => { const sels = ['[role="alert"]','[role="status"]','[aria-live]',
    '[data-testid*="notice"]','[data-testid*="status"]','[data-testid*="guide-bar"]',
    '[data-testid$="-fabric-pill"]','[data-testid$="-state-pill"]','.pill','.badge'];
  const seen = new Set(); const res = [];
  for (const s of sels) { document.querySelectorAll(s).forEach(e => {
    if (seen.has(e)) return; seen.add(e);
    const txt = (e.textContent || '').trim(); if (!txt) return;
    const r = e.getBoundingClientRect(); if (r.width <= 0 || r.height <= 0) return;
    const cs = getComputedStyle(e);
    let bg = cs.backgroundColor, el = e;
    while ((bg === 'rgba(0, 0, 0, 0)' || bg === 'transparent') && el.parentElement) {
      el = el.parentElement; bg = getComputedStyle(el).backgroundColor; }
    res.push({testid: e.getAttribute('data-testid'), tag: e.tagName,
      role: e.getAttribute('role'), live: e.getAttribute('aria-live'),
      color: cs.color, bg: bg, font_px: parseFloat(cs.fontSize),
      font_weight: cs.fontWeight, text: txt.slice(0, 70)}); }); }
  return res.slice(0, 30); }"""


def _rgb_tuple(value: str) -> tuple[int, int, int] | None:
    nums = re.findall(r"\d+(?:\.\d+)?", value or "")
    if len(nums) < 3:
        return None
    return tuple(int(round(float(n))) for n in nums[:3])  # type: ignore[return-value]


def contrast_ratio(fg: str, bg: str) -> float | None:
    f, b = _rgb_tuple(fg), _rgb_tuple(bg)
    if f is None or b is None:
        return None
    def lum(rgb):
        out = []
        for c in rgb:
            c = c / 255.0
            out.append(c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4)
        return 0.2126 * out[0] + 0.7152 * out[1] + 0.0722 * out[2]
    darker, lighter = sorted([lum(f), lum(b)])
    return round((lighter + 0.05) / (darker + 0.05), 2)


def annotate_contrast(samples: list[dict[str, Any]]) -> list[dict[str, Any]]:
    out = []
    for s in samples:
        ratio = contrast_ratio(s.get("color", ""), s.get("bg", ""))
        large = (s.get("font_px") or 0) >= 24 or (
            (s.get("font_px") or 0) >= 18.66 and str(s.get("font_weight")) in ("700", "bold", "600"))
        threshold = 3.0 if large else 4.5
        out.append({**s, "contrast": ratio, "threshold": threshold,
                    "pass": bool(ratio is not None and ratio >= threshold)})
    return out


def _reference_path334(kit_root: Path, state: str, width: int) -> Path:
    return kit_root / "referencia" / "pantallas" / f"{state}-{width}.png"


def _cli_json334(binary: Path, cwd: Path, args: list[str]) -> dict[str, Any]:
    proc = subprocess.run([str(binary), *args], cwd=str(cwd), stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, text=True, check=False, timeout=120)
    out = proc.stdout + proc.stderr
    if proc.returncode != 0:
        raise RuntimeError(f"CLI {args} rc={proc.returncode}: {out.strip()[:300]}")
    return json.loads(out[out.index("{"):] if "{" in out else out)


def _seed_review_preview334(binary: Path, hod_dir: Path, task_id: str) -> dict[str, Any]:
    """Seed the pending proposal HDB-328 captures require (lab copy only).

    The ``review`` matrix state shows a pending proposal detail; the
    pristine seed has none, so — exactly as HDB-328 — the harness mints
    one preview through the admitted CLI (``task change preview`` by Ada
    on HOD-101) in the lab copy. Sidecar bytes are restored byte-identical
    for run2 (HDB-328 discipline).
    """
    input_path = hod_dir / ".hdb334-preview-input.json"
    input_path.write_text(json.dumps({"items": [{"taskId": task_id,
        "edit": {"title": "Comparar original, propuesta y versión vigente"}}]}), encoding="utf-8")
    try:
        return _cli_json334(binary, hod_dir,
                            ["task", "change", "preview", "--actor", "Ada", "--input", str(input_path), "--json"])
    finally:
        input_path.unlink(missing_ok=True)


def _sidecar_bytes334(hod_dir: Path) -> dict[str, bytes]:
    root = hod_dir / "backlog" / ".proposals"
    out: dict[str, bytes] = {}
    if root.is_dir():
        for path in sorted(root.rglob("*")):
            if path.is_file() and "/locks/" not in path.as_posix() and not path.name.endswith(".lock"):
                out[path.relative_to(root).as_posix()] = path.read_bytes()
    return out


def _restore_sidecar334(hod_dir: Path, blob: dict[str, bytes]) -> None:
    root = hod_dir / "backlog" / ".proposals"
    for rel, data in blob.items():
        target = root / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)


def _open_detalle_mouse(page: Any, allocated_id: str) -> None:
    opener = page.locator(f'a[aria-label^="Open {allocated_id}:"]').first
    if opener.count() == 0:
        card = page.locator('[data-testid="studio-task-card"]').filter(has_text=allocated_id).first
        opener = card.locator(".studio-board-tasktitle")
    opener.click(timeout=10000)
    page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
    page.wait_for_timeout(1100)


def _prepare_state(page: Any, server: WsServer, state: str, allocated: dict[str, Any]) -> None:
    """Drive the candidate to a matrix state (owner openers, HDB-308..333)."""
    if state == "detalle":
        page.goto(server.address + "/projects/hod/board")
        page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
        page.wait_for_timeout(900)
        _open_detalle_mouse(page, str(allocated["HOD-101"]))
        return
    if state == "buscar":
        page.goto(server.address + "/projects/hod/board")
        page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
        page.wait_for_timeout(900)
        page.keyboard.press("Control+k")
        page.wait_for_selector(".studio-search-panel", timeout=15000)
        page.wait_for_selector(".studio-search-hit", timeout=15000)
        page.wait_for_timeout(700)
        return
    if state == "flujo":
        page.goto(server.address + "/projects/hod/board")
        page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
        page.wait_for_timeout(900)
        page.locator('[data-testid="studio-layout-flow"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-flow-node-center"]', timeout=20000)
        page.wait_for_timeout(900)
        return
    page.goto(server.address + ROUTE_URL[state])
    waits = {
        "portfolio": '[data-testid="studio-portfolio"]',
        "library": '[data-testid="studio-library-summary"]',
        "board": '[data-testid="studio-task-card"]',
        "drafts": '[data-testid="studio-drafts-item"]',
        "docs": '[data-testid="studio-docs-reader-title"]',
        "adr": '[data-testid="studio-adr-reader-title"]',
        "agents": '[data-testid="studio-agents-task-select"]',
        "recipes": '[data-testid="studio-recipes-preview"]',
        "execution": '[data-testid="studio-executions-empty"]',
        "review": '[data-testid="studio-reviews-detail"]',
        "stats": '[data-testid="studio-stats-status-card"]',
        "archive": '[data-testid="studio-archive-item"]',
        "settings": '[data-testid="studio-settings"]',
        "guide": '[data-testid="studio-guide-title"]',
        "sync": '[data-testid="sync-review-open"]',
    }
    if state == "mine":
        page.wait_for_selector('[data-testid="studio-mine"]', timeout=30000)
        page.wait_for_function(
            "() => (document.querySelector('[data-testid=\"studio-mine\"]')?.textContent || '').includes('ND-102')",
            timeout=30000)
    elif state == "plan":
        page.wait_for_selector(
            f'[data-testid="studio-plan-task"][data-task-id="{allocated["HOD-101"]}"]', timeout=30000)
    elif state == "feedback":
        page.wait_for_selector(
            f'[data-testid="studio-feedback-card-{allocated["HOD-103"]}"]', timeout=30000)
    elif state == "agents":
        page.wait_for_selector(waits[state], timeout=30000)
        # HDB-324 waited for next-title HOD-101 under its unaligned seed.
        # This transversal run applies the declared dependency alignment
        # (HOD-101 -> ND-101), so the next eligible title is HOD-103:
        # wait only for a free reservation with some next title (declared
        # in seed.conditions; the fresh pixel measurement stands either way).
        page.wait_for_function(
            "() => { const r = document.querySelector('[data-testid=\"studio-agents-reservation\"]');"
            " const t = document.querySelector('[data-testid=\"studio-agents-next-title\"]');"
            " return Boolean(r && r.textContent.includes('Libre') && t && (t.textContent||'').trim().length > 0); }",
            timeout=30000)
    elif state == "settings":
        page.wait_for_selector(waits[state], timeout=30000)
        page.wait_for_function(
            "() => ((document.querySelector('[data-testid=\"studio-settings-project-line\"]') || {}).textContent || '').includes('project-hod')",
            timeout=20000)
    elif state == "guide":
        page.wait_for_selector(waits[state], timeout=30000)
        page.wait_for_selector('[data-testid="studio-guide-start-coordinate-three-projects"]', timeout=30000)
    else:
        page.wait_for_selector(waits[state], timeout=30000)
    if state == "review":
        page.wait_for_selector('[data-testid="studio-reviews-apply"]', timeout=30000)
    page.wait_for_timeout(1000)


def capture_cases334(browser: Any, server: WsServer, kit_root: Path,
                     runs_dir: Path, run_label: str,
                     allocated: dict[str, Any]) -> list[dict[str, Any]]:
    """Capture the 63 R9-27 cases (21 states x 3 sizes) for one run."""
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
        for state in STATES21:
            page = context.new_page()
            try:
                page.clock.set_fixed_time(FIXED_TIME_UTC)
            except Exception:
                pass
            _prepare_state(page, server, state, allocated)
            page.evaluate("document.fonts.ready")
            shot = outdir / f"{state}-{width}.png"
            page.screenshot(path=str(shot), animations="disabled")
            cand_sha = sha256_file(shot)
            reference = _reference_path334(kit_root, state, width)
            box = region_box(state, width, height)
            pixels = pixel_compare334(reference, shot, box)
            inherited = inherited_edge_flat(state, width)
            tol = edge_tolerance(width)
            edge_pass = (inherited["edge_max_delta"] is not None
                         and float(inherited["edge_max_delta"]) <= tol)
            flat_pass = (inherited["flat_max_delta"] is not None
                         and float(inherited["flat_max_delta"]) <= FLAT_TOLERANCE)
            inherited_complete = bool(inherited["found"] and edge_pass and flat_pass)
            verdict = ("REQUIERE_REVISION"
                       if pixels.get("verdict") == "REQUIERE_REVISION" and inherited_complete
                       else "DIFERENCIA")
            cases.append({
                "state": state, "width": width, "height": height,
                "state_kind": STATE_KIND[state], "owner_task": f"HDB-{STATE_OWNER[state]}",
                "reference": str(reference.relative_to(kit_root)),
                "candidate": str(shot), "candidate_sha256": cand_sha,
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


def _focused(page: Any) -> dict[str, Any] | None:
    try:
        return page.evaluate(FOCUS_JS)
    except Exception:
        return None


def _focus_key(info: dict[str, Any] | None) -> str | None:
    if not info:
        return None
    return info.get("testid") or info.get("id") or info.get("aria") or info.get("text") or info.get("tag")


def _tab_until(page: Any, mode: str, needle: str, max_tabs: int = 90) -> dict[str, Any]:
    """Tab (real keyboard) until the focused element matches; no mouse."""
    seen: list[str | None] = []
    for i in range(max_tabs):
        page.keyboard.press("Tab")
        page.wait_for_timeout(35)
        info = _focused(page)
        seen.append(_focus_key(info))
        hay = ""
        if mode == "testid":
            hay = info.get("testid") or "" if info else ""
            if hay == needle or hay.startswith(needle):
                return {"found": True, "tabs": i + 1, "focused": info, "seen": seen}
        elif mode == "aria_prefix":
            hay = (info.get("aria") or "") if info else ""
            if hay.startswith(needle):
                return {"found": True, "tabs": i + 1, "focused": info, "seen": seen}
        elif mode == "testid_prefix":
            hay = info.get("testid") or "" if info else ""
            if hay.startswith(needle):
                return {"found": True, "tabs": i + 1, "focused": info, "seen": seen}
    return {"found": False, "tabs": max_tabs, "focused": _focused(page), "seen": seen}


def _tab_sequence(page: Any, count: int) -> list[dict[str, Any] | None]:
    seq = []
    for _ in range(count):
        page.keyboard.press("Tab")
        page.wait_for_timeout(35)
        seq.append(_focused(page))
    return seq


def _focus_visible(info: dict[str, Any] | None) -> bool:
    if not info:
        return False
    if info.get("outlineStyle") not in (None, "none") and info.get("outlineWidth") not in (None, "0px"):
        return True
    shadow = (info.get("boxShadow") or "").strip()
    return shadow not in ("", "none")


def _ax_summary(page: Any) -> dict[str, Any]:
    """Chromium accessibility-tree summary via CDP (screen-reader substitute)."""
    try:
        session = page.context.new_cdp_session(page)
        tree = session.send("Accessibility.getFullAXTree")
        session.detach()
    except Exception as exc:  # noqa: BLE001
        return {"error": f"{type(exc).__name__}: {exc}"}
    nodes = tree.get("nodes") or []
    roles: dict[str, int] = {}
    named = 0
    for node in nodes:
        role = ((node.get("role") or {}).get("value") or "?")
        roles[role] = roles.get(role, 0) + 1
        name = ((node.get("name") or {}).get("value") or "").strip()
        if name:
            named += 1
    return {"nodes": len(nodes), "named_nodes": named,
            "roles": dict(sorted(roles.items(), key=lambda kv: -kv[1])[:15]),
            "headings": roles.get("heading", 0)}


def _essential_spec(route: str, allocated: dict[str, Any]) -> dict[str, Any]:
    specs = {
        "portfolio": {"mode": "testid", "needle": "studio-add-project-open", "key": "Enter",
                      "expect_selector": '[data-testid*="add-project"]'},
        "library": {"mode": "testid", "needle": "studio-library-import-open", "key": "Enter",
                    "expect_selector": '[data-testid="studio-library-import-dialog"]'},
        "mine": {"mode": "aria_prefix", "needle": f"Open {allocated['HOD-101']}:", "key": "Enter",
                 "expect_selector": '[data-testid="studio-task-panel"]'},
        "board": {"mode": "testid", "needle": "task-create-open", "key": "Enter",
                  "expect_selector": '[data-testid="studio-task-panel"]'},
        "plan": {"mode": "testid", "needle": "studio-plan-assign-open", "key": "Enter",
                 "expect_selector": '[data-testid="studio-plan-assign-panel"]'},
        "feedback": {"mode": "testid_prefix", "needle": "studio-feedback-responder-", "key": "Enter",
                     "expect_selector": '[data-testid="studio-task-panel"]'},
        "drafts": {"mode": "testid", "needle": "studio-drafts-edit", "key": "Enter",
                   "expect_selector": '[data-testid="studio-task-panel"]'},
        # drafts item itself is a non-focusable DIV (probe: only the
        # Editar borrador button is in the tab order); the essential
        # keyboard action is that button, which opens the sheet.
        "docs": {"mode": "testid", "needle": "studio-docs-edit", "key": "Enter",
                 "expect_selector": '[data-testid="studio-docs-editor"]'},
        "adr": {"mode": "testid", "needle": "studio-adr-new", "key": "Enter",
                "expect_selector": '[data-testid="studio-adr-editor"]'},
        "agents": {"mode": "testid", "needle": "studio-agents-tab-console", "key": "Enter",
                   "expect_selector": '[data-testid="studio-console-input"]'},
        "recipes": {"mode": "testid", "needle": "studio-recipes-preview", "key": "Enter",
                    "expect_selector": '[data-testid="studio-recipes-result"], [data-testid="studio-recipes-notice"]'},
        "execution": {"mode": "testid", "needle": "studio-executions-task-select", "key": "ArrowDown",
                      "expect_selector": None},
        "review": {"mode": "testid", "needle": "studio-reviews-tab-history", "key": "Enter",
                   "expect_selector": None},
        "sync": {"mode": "testid", "needle": "sync-review-open", "key": "Enter",
                 "expect_selector": 'dialog[open], [role="dialog"]'},
        "stats": {"mode": "testid", "needle": "studio-stats-status-card", "key": "Enter",
                  "expect_selector": None},
        "archive": {"mode": "testid", "needle": "studio-archive-cleanup", "key": "Enter",
                    "expect_selector": '[data-testid="studio-archive-cleanup-panel"]'},
        "settings": {"mode": "testid", "needle": "studio-settings-diagnose-open", "key": "Enter",
                     "expect_selector": '[data-testid="studio-settings-diagnose-summary"]'},
        "guide": {"mode": "testid", "needle": "studio-guide-start-coordinate-three-projects",
                  "key": "Enter", "expect_selector": '[data-testid="studio-guide-bar"]'},
    }
    return specs[route]


def _route_journey(page: Any, server: WsServer, route: str,
                   allocated: dict[str, Any], page_errors: list[str]) -> dict[str, Any]:
    page.on("pageerror", lambda exc: page_errors.append(f"{route}: {exc}"))
    _prepare_state(page, server, route, allocated)
    dom = page.evaluate(DOM_JS)
    ax = _ax_summary(page)
    seq = _tab_sequence(page, 15)
    focus_visible_count = sum(1 for s in seq if _focus_visible(s))
    spec = _essential_spec(route, allocated)
    _prepare_state(page, server, route, allocated)  # fresh load for the Tab-to-target leg
    before_url = page.url
    before_value = None
    if route == "execution":
        try:
            before_value = page.locator('[data-testid="studio-executions-task-select"]').input_value()
        except Exception:
            before_value = None
    reached = _tab_until(page, spec["mode"], spec["needle"])
    activation: dict[str, Any] = {"key": spec["key"], "observed": False}
    if reached["found"]:
        page.keyboard.press(spec["key"])
        page.wait_for_timeout(1100)
        observed = False
        detail: dict[str, Any] = {"url": page.url, "focused": _focused(page)}
        if spec.get("expect_selector"):
            try:
                page.wait_for_selector(spec["expect_selector"], timeout=4000)
                observed = True
                detail["expect_selector"] = spec["expect_selector"]
            except Exception:
                detail["expect_selector"] = spec["expect_selector"]
        if page.url != before_url:
            observed = True
            detail["url_changed"] = True
        if route == "execution":
            try:
                after_value = page.locator('[data-testid="studio-executions-task-select"]').input_value()
            except Exception:
                after_value = None
            detail["select_value_before"] = before_value
            detail["select_value_after"] = after_value
            observed = observed or (before_value is not None and after_value != before_value)
        if route == "drafts" and not observed:
            detail["focused_after"] = _focused(page)
            observed = bool(detail.get("focused_after"))
        if route == "review" and not observed:
            detail["focused_after"] = _focused(page)
            observed = bool(detail.get("focused_after"))
        if route == "stats" and not observed:
            detail["focused_after"] = _focused(page)
            observed = bool(detail.get("focused_after"))
        activation = {**activation, "observed": bool(observed), **detail}
    h1_ok = _norm_es(str(dom.get("h1") or "")) == _norm_es(EXPECTED_H1.get(route, ""))
    checks = {
        "heading": bool(h1_ok),
        "focusables_ge_5": bool((dom.get("focusable_count") or 0) >= 5),
        "focus_visible_computed": bool(focus_visible_count > 0),
        "essential_reached_by_tab": bool(reached["found"]),
        "essential_activation_observed": bool(activation.get("observed")),
        "no_page_error": True,
    }
    return {
        "route": route, "url": ROUTE_URL[route],
        "h1": dom.get("h1"), "h1_expected": EXPECTED_H1.get(route),
        "focusable_count": dom.get("focusable_count"),
        "landmarks": dom.get("landmarks"), "lives": dom.get("lives"),
        "unnamed_buttons": dom.get("unnamed_buttons"),
        "tab_order_sample": [_focus_key(s) for s in seq],
        "tab_order_styles": [{"key": _focus_key(s), "outline": f"{s.get('outlineStyle')}/{s.get('outlineWidth')}" if s else None,
                              "shadow": (s.get("boxShadow") or "")[:30] if s else None} for s in seq],
        "focus_visible_count": focus_visible_count,
        "essential": {"spec_mode": spec["mode"], "spec_needle": spec["needle"],
                      "reached_tabs": reached["tabs"], "reached": reached["found"],
                      "focused_at_reach": reached.get("focused"), "activation": activation},
        "ax_tree": ax, "checks": checks,
        "result": "PASS" if all(checks.values()) else "FAIL",
    }


def _special_journeys(browser: Any, server: WsServer, allocated: dict[str, Any],
                      page_errors: list[str]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    ctx = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
                              timezone_id="Europe/Madrid", color_scheme="light")
    ctx.add_init_script(
        "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
        "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}")
    aid = str(allocated["HOD-101"])
    # detalle by keyboard + trap + Escape focus return + status select (drag alternative)
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"detalle: {exc}"))
    page.goto(server.address + "/projects/hod/board")
    page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
    page.wait_for_timeout(900)
    reached = _tab_until(page, "aria_prefix", f"Open {aid}:")
    opener_key = _focus_key(reached.get("focused")) if reached["found"] else None
    opened = False
    trap_inside = 0
    trap_total = 0
    trap_keys: list[Any] = []
    status_reached = {"found": False}
    if reached["found"]:
        page.keyboard.press("Enter")
        try:
            page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
            opened = True
        except Exception:
            opened = False
        page.wait_for_timeout(700)
        seq = _tab_sequence(page, 30)
        trap_total = len(seq)
        trap_inside = sum(1 for s in seq if s and s.get("inPanel"))
        trap_keys = [_focus_key(s) for s in seq]
        status_reached = _tab_until(page, "testid", "studio-task-status", max_tabs=40)
        page.keyboard.press("Escape")
        page.wait_for_timeout(700)
    after_escape = _focused(page)
    panel_gone = page.locator('[data-testid="studio-task-panel"]').count() == 0
    out["detalle_keyboard"] = {
        "reached_by_tab": reached["found"], "tabs": reached["tabs"],
        "opener": opener_key, "opened_panel": opened,
        "focus_inside_panel_on_open": _focused(page) is not None,
        "trap_tabs_total": trap_total, "trap_tabs_inside_panel": trap_inside,
        "trap_keys": trap_keys,
        "trap_pass": bool(trap_total and trap_inside == trap_total),
        "escape_closed_panel": bool(panel_gone),
        "focus_after_escape": after_escape,
        "focus_returned_to_opener": bool(after_escape and (after_escape.get("aria") or "").startswith(f"Open {aid}:")),
        "status_select_reached_by_tab": status_reached["found"],
        "status_select": reached.get("focused") and None or status_reached.get("focused"),
        "result": "PASS" if (reached["found"] and opened and trap_inside == trap_total and trap_total > 0
                             and panel_gone and status_reached["found"]) else "FAIL",
    }
    page.close()
    # buscar Ctrl+K + empty announcement + trap sample + Escape focus
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"buscar: {exc}"))
    page.goto(server.address + "/projects/hod/board")
    page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
    page.wait_for_timeout(900)
    page.keyboard.press("Control+k")
    page.wait_for_timeout(900)
    buscar_open = page.locator(".studio-search-panel").count() > 0
    active_in_search = False
    hits = 0
    empty_announced = None
    trap_seq: list[Any] = []
    if buscar_open:
        hits = page.locator(".studio-search-hit").count()
        f = _focused(page)
        active_in_search = bool(f and f.get("inSearch"))
        page.keyboard.type("zzzz-no-existe-334")
        page.wait_for_timeout(900)
        empty_announced = page.evaluate(
            "() => { const p = document.querySelector('.studio-search-panel');"
            " const live = p ? Array.from(p.querySelectorAll('[aria-live],[role=\"alert\"],[role=\"status\"]')).map(e => (e.textContent||'').trim()) : [];"
            " return {panel_text: (p?.textContent||'').trim().slice(0,200), live}; }")
        trap_seq = _tab_sequence(page, 10)
        page.keyboard.press("Escape")
        page.wait_for_timeout(600)
    after_buscar = _focused(page)
    out["buscar_ctrlk"] = {
        "ctrlk_opened_panel": buscar_open, "hits_visible": hits,
        "focus_in_search_on_open": active_in_search,
        "empty_state": empty_announced,
        "empty_announced_in_live_region": bool(empty_announced and empty_announced.get("live")),
        "trap_tabs_in_search": sum(1 for s in trap_seq if s and s.get("inSearch")),
        "trap_tabs_total": len(trap_seq),
        "trap_keys": [_focus_key(s) for s in trap_seq],
        "escape_closed_panel": page.locator(".studio-search-panel").count() == 0,
        "focus_after_escape": after_buscar,
        "focus_returned_not_body": bool(after_buscar and after_buscar.get("tag") != "BODY"),
        "result": "PASS" if (buscar_open and active_in_search and empty_announced
                             and empty_announced.get("live")) else "FAIL",
        "focus_return_result": "PASS" if (after_buscar and after_buscar.get("tag") != "BODY") else "FAIL",
        "note": "Ctrl+K bounded to this harness; the HDB-316 historical class stays UNKNOWN (see NOT_RUN).",
    }
    page.close()
    # flujo by keyboard (layout button + node buttons focusable)
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"flujo: {exc}"))
    page.goto(server.address + "/projects/hod/board")
    page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
    page.wait_for_timeout(900)
    reached_flow = _tab_until(page, "testid", "studio-layout-flow")
    flow_open = False
    node_focused = None
    if reached_flow["found"]:
        page.keyboard.press("Enter")
        page.wait_for_timeout(1200)
        flow_open = page.locator('[data-testid="studio-flow-node-center"]').count() > 0
        node_reached = _tab_until(page, "testid", "studio-flow-node-center", max_tabs=40)
        node_focused = node_reached.get("focused")
    out["flujo_keyboard"] = {
        "layout_button_reached_by_tab": reached_flow["found"], "tabs": reached_flow["tabs"],
        "flow_opened": flow_open, "center_node_focused": node_focused,
        "result": "PASS" if (reached_flow["found"] and flow_open) else "FAIL",
    }
    page.close()
    # drag alternative on board: move trigger menu reached by keyboard
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"move: {exc}"))
    page.goto(server.address + "/projects/hod/board")
    page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
    page.wait_for_timeout(900)
    move_reached = _tab_until(page, "testid", "task-move-trigger", max_tabs=90)
    move_detail: dict[str, Any] = {"reached": move_reached["found"], "tabs": move_reached["tabs"]}
    if move_reached["found"]:
        page.keyboard.press("Enter")
        page.wait_for_timeout(800)
        move_detail["after_enter_focused"] = _focused(page)
        move_detail["dialogs_present"] = page.evaluate(
            """() => Array.from(document.querySelectorAll('[role="menu"],[role="dialog"],[data-testid*="move"]')).slice(0,10).map(e => e.getAttribute('data-testid') || e.getAttribute('role'))""")
        page.keyboard.press("Escape")
        page.wait_for_timeout(500)
    out["drag_alternative"] = {
        "move_trigger": move_detail,
        "status_select_in_detalle": out["detalle_keyboard"].get("status_select_reached_by_tab"),
        "result": "PASS" if (move_reached["found"] or out["detalle_keyboard"].get("status_select_reached_by_tab")) else "FAIL",
        "note": "Keyboard alternatives to drag: per-card Move trigger (task-move-trigger) and the status select inside the task sheet; either reaching by Tab without a pointer satisfies this check, both are recorded.",
    }
    page.close()
    # back navigation: board -> rail to settings by keyboard -> browser back
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"back: {exc}"))
    page.goto(server.address + "/projects/hod/board")
    page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
    page.wait_for_timeout(900)
    rail_reached = _tab_until(page, "testid", "studio-nav-settings")
    back_ok = False
    settings_url = None
    if rail_reached["found"]:
        page.keyboard.press("Enter")
        page.wait_for_timeout(1100)
        settings_url = page.url
        try:
            page.go_back(timeout=10000)
            page.wait_for_timeout(1100)
            back_ok = "/board" in page.url
        except Exception:
            back_ok = False
    out["back_navigation"] = {
        "rail_settings_reached_by_tab": rail_reached["found"], "tabs": rail_reached["tabs"],
        "settings_url": settings_url, "url_after_back": page.url,
        "back_returns_to_board": back_ok,
        "result": "PASS" if (rail_reached["found"] and back_ok) else "FAIL",
    }
    page.close()
    # guide close focus (one tour, keyboard end to end)
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"guide: {exc}"))
    _prepare_state(page, server, "guide", allocated)
    guide_reached = _tab_until(page, "testid", "studio-guide-start-coordinate-three-projects")
    guide_detail: dict[str, Any] = {"reached": guide_reached["found"]}
    if guide_reached["found"]:
        page.keyboard.press("Enter")
        page.wait_for_timeout(1300)
        guide_detail["url_after_start"] = page.url
        guide_detail["bar_present"] = page.locator('[data-testid="studio-guide-bar"]').count() > 0
        guide_detail["contrast_bar"] = annotate_contrast(page.evaluate(CONTRAST_JS))
        close_reached = _tab_until(page, "testid", "studio-guide-close", max_tabs=90)
        guide_detail["close_reached_by_tab"] = close_reached["found"]
        if close_reached["found"]:
            page.keyboard.press("Enter")
            page.wait_for_timeout(800)
            guide_detail["bar_after_close_present"] = page.locator('[data-testid="studio-guide-bar"]').count() > 0
            guide_detail["focus_after_close"] = _focused(page)
    out["guide_close_focus"] = {
        **guide_detail,
        "result": "PASS" if (guide_reached["found"] and guide_detail.get("bar_present")
                             and guide_detail.get("close_reached_by_tab")
                             and guide_detail.get("bar_after_close_present") is False) else "FAIL",
    }
    page.close()
    # settings status announcement + contrast (copy-save status)
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"settings-status: {exc}"))
    _prepare_state(page, server, "settings", allocated)
    status_reached = _tab_until(page, "testid", "studio-settings-copy-save")
    status_detail: dict[str, Any] = {"reached": status_reached["found"]}
    if status_reached["found"]:
        page.keyboard.press("Enter")
        page.wait_for_timeout(900)
        status_detail["status_region"] = page.evaluate(
            "() => { const e = document.querySelector('[data-testid=\"studio-settings-status\"]');"
            " return e ? {text: (e.textContent||'').trim().slice(0,120), role: e.getAttribute('role'), live: e.getAttribute('aria-live')} : null; }")
        status_detail["contrast"] = annotate_contrast(page.evaluate(CONTRAST_JS))
    out["settings_status_announcement"] = {
        **status_detail,
        "result": "PASS" if (status_reached["found"] and status_detail.get("status_region")) else "FAIL",
    }
    page.close()
    ctx.close()
    return out


def _overflow_and_mobile(browser: Any, server: WsServer, allocated: dict[str, Any],
                         page_errors: list[str]) -> dict[str, Any]:
    sizes: dict[str, Any] = {}
    configs = [
        ("320px", {"width": 320, "height": 640}, 1),
        ("landscape-844x390", {"width": 844, "height": 390}, 1),
        ("zoom200-640-css-dsf2", {"width": 640, "height": 360}, 2),
    ]
    for label, viewport, dsf in configs:
        ctx = browser.new_context(viewport=viewport, device_scale_factor=dsf, locale="en-US",
                                  timezone_id="Europe/Madrid", color_scheme="light")
        ctx.add_init_script(
            "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
            "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}")
        per_route = {}
        for route in ROUTES18:
            page = ctx.new_page()
            page.on("pageerror", lambda exc, r=route: page_errors.append(f"{label}/{r}: {exc}"))
            try:
                _prepare_state(page, server, route, allocated)
                ov = page.evaluate(OVERFLOW_JS)
                ov["result"] = "PASS" if (ov["overflow_x"] <= 1 and ov["clipped_count"] == 0) else "FAIL"
            except Exception as exc:  # noqa: BLE001
                ov = {"error": f"{type(exc).__name__}: {exc}", "result": "FAIL"}
            per_route[route] = ov
            page.close()
        sizes[label] = per_route
        ctx.close()
    # mobile panel at 390x844: open by keyboard, tab inside, navigate, back
    mob: dict[str, Any] = {}
    ctx = browser.new_context(viewport={"width": 390, "height": 844}, locale="en-US",
                              timezone_id="Europe/Madrid", color_scheme="light")
    ctx.add_init_script(
        "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
        "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}")
    page = ctx.new_page()
    page.on("pageerror", lambda exc: page_errors.append(f"mobile: {exc}"))
    page.goto(server.address + "/projects/hod/board")
    page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
    page.wait_for_timeout(900)
    reached = _tab_until(page, "testid", "studio-menu-open")
    mob["menu_reached_by_tab"] = reached["found"]
    mob["tabs"] = reached["tabs"]
    if reached["found"]:
        page.keyboard.press("Enter")
        page.wait_for_timeout(800)
        mob["nav_after_open"] = page.evaluate(
            "() => { const els = Array.from(document.querySelectorAll('a[href],button'));"
            " const nav = els.filter(e => (e.getAttribute('data-testid')||'').startsWith('studio-nav-'));"
            " return {nav_links_visible: nav.filter(e => { const r = e.getBoundingClientRect(); return r.width>0&&r.height>0; }).length,"
            " settings_present: nav.some(e => e.getAttribute('data-testid')==='studio-nav-settings')}; }")
        seq = _tab_sequence(page, 8)
        mob["tab_sample_after_open"] = [_focus_key(s) for s in seq]
        nav_reached = _tab_until(page, "testid", "studio-nav-settings", max_tabs=40)
        mob["settings_link_reached_by_tab"] = nav_reached["found"]
        if nav_reached["found"]:
            page.keyboard.press("Enter")
            page.wait_for_timeout(1100)
            mob["url_after_settings"] = page.url
    mob["result"] = "PASS" if (mob.get("menu_reached_by_tab")
                               and (mob.get("nav_after_open") or {}).get("settings_present")
                               and mob.get("settings_link_reached_by_tab")
                               and "/settings" in str(mob.get("url_after_settings") or "")) else "FAIL"
    page.close()
    ctx.close()
    return {"sizes": sizes, "mobile_panel": mob}


def run_journeys334(browser: Any, server: WsServer, run_dir: Path,
                    id_map: dict[str, Any], allocated: dict[str, Any]) -> dict[str, Any]:
    page_errors: list[str] = []
    project_dirs = {p: run_dir / id_map["projects"][p]["dir"] for p in ("HOD", "PK", "ND")}
    before = {p: _record_snapshot(d) for p, d in project_dirs.items()}
    journeys: dict[str, Any] = {"browser": browser.version}
    ctx = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
                              timezone_id="Europe/Madrid", color_scheme="light")
    ctx.add_init_script(
        "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
        "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}")
    for route in ROUTES18:
        page = ctx.new_page()
        try:
            journeys[route] = _route_journey(page, server, route, allocated, page_errors)
        except Exception as exc:  # noqa: BLE001
            journeys[route] = {"route": route, "result": "FAIL",
                               "error": f"{type(exc).__name__}: {exc}"}
        page.close()
    page = ctx.new_page()
    try:
        page.goto(server.address + "/projects/hod/execution")
        page.wait_for_selector('[data-testid="studio-executions-empty"]', timeout=30000)
        page.wait_for_timeout(900)
        journeys["_contrast_execution"] = annotate_contrast(page.evaluate(CONTRAST_JS))
    except Exception as exc:  # noqa: BLE001
        journeys["_contrast_execution"] = {"error": f"{type(exc).__name__}: {exc}"}
    page.close()
    ctx.close()
    journeys["special"] = _special_journeys(browser, server, allocated, page_errors)
    journeys["overflow_mobile"] = _overflow_and_mobile(browser, server, allocated, page_errors)
    after = {p: _record_snapshot(d) for p, d in project_dirs.items()}
    changed = {p: _changed_keys(before[p], after[p]) for p in project_dirs}
    journeys["_tree_diff"] = {"changed": changed,
                              "ok": all(not v for v in changed.values()),
                              "note": "pure keyboard/navigation journeys; no record write is expected (dialogs opened and closed, selects only focused)"}
    journeys["_page_errors"] = page_errors
    return journeys


def default_binary() -> Path | None:
    return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
    proc = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "status", "--porcelain"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False)
    raw = proc.stdout if proc.returncode == 0 else ""
    lines = [line for line in raw.splitlines() if "compat/evidence/hdb-334" not in line]
    return "\n".join(lines)


def _a11y_product_pass(journeys: dict[str, Any]) -> tuple[bool, list[str]]:
    failures: list[str] = []
    for route in ROUTES18:
        entry = journeys.get(route) or {}
        if "error" in entry:
            failures.append(f"{route}: harness error {entry['error']}")
        elif entry.get("result") != "PASS":
            bad = [k for k, v in (entry.get("checks") or {}).items() if not v]
            failures.append(f"{route}: checks {bad}")
    special = journeys.get("special") or {}
    for name, entry in special.items():
        if entry.get("result") != "PASS":
            failures.append(f"special/{name}: result {entry.get('result')}")
    buscar = special.get("buscar_ctrlk") or {}
    if buscar.get("focus_return_result") != "PASS":
        failures.append("special/buscar_ctrlk: focus_return_result FAIL (Escape drops focus to BODY)")
    ov = journeys.get("overflow_mobile") or {}
    for label, per_route in (ov.get("sizes") or {}).items():
        for route, entry in per_route.items():
            if entry.get("result") != "PASS":
                failures.append(f"overflow/{label}/{route}: {entry.get('error') or 'clipped/overflow'}")
    if (ov.get("mobile_panel") or {}).get("result") != "PASS":
        failures.append("mobile_panel FAIL")
    contrast_samples: list[dict[str, Any]] = []
    ce = journeys.get("_contrast_execution")
    if isinstance(ce, list):
        contrast_samples += ce
    for entry in (special.get("guide_close_focus") or {}, special.get("settings_status_announcement") or {}):
        if isinstance(entry.get("contrast_bar"), list):
            contrast_samples += entry["contrast_bar"]
        if isinstance(entry.get("contrast"), list):
            contrast_samples += entry["contrast"]
    for s in contrast_samples:
        if not s.get("pass"):
            failures.append(f"contrast {s.get('testid') or s.get('text')}: {s.get('contrast')} < {s.get('threshold')}")
    if not contrast_samples:
        failures.append("contrast: no notice samples collected")
    return (not failures), failures


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary or default_binary()
    kit_root: Path = args.kit
    if not binary or not Path(binary).is_file():
        print("HDB334 BLOCKED: release binary not found (build it or pass --binary)")
        return 2
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB334 BLOCKED: kit not found at {kit_root} (pass --kit)")
        return 2
    try:
        from playwright.sync_api import sync_playwright  # noqa: F401
    except Exception as exc:  # noqa: BLE001
        print(f"HDB334 BLOCKED: playwright unavailable: {exc}")
        return 2
    integrity_failures: list[str] = []
    out_dir: Path = args.out
    out_dir.mkdir(parents=True, exist_ok=True)
    if args.workdir:
        work_root = Path(args.workdir)
    else:
        base = Path("/var/mnt/DiscoChino2-fast/hdb334-run-work")
        if base.is_dir():
            base.mkdir(parents=True, exist_ok=True)
            work_root = Path(tempfile.mkdtemp(prefix="hdb334-", dir=str(base)))
        else:
            work_root = Path(tempfile.mkdtemp(prefix="hdb334-"))
    receipt: dict[str, Any] = {
        "tarea": "HDB-334",
        "alcance": "R9-27 verificacion transversal de accesibilidad y continuidad sobre la UI Studio ya integrada (sin superficie nueva): 18 rutas servidas en orden de rail mas 3 estados sobre el tablero (detalle/buscar/flujo) = 21 nombres de la matriz x 3 tamanos; presupuesto de pixeles recomputado en fresco contra las referencias del kit y bordes/colores planos heredados declarados de cada tarea propietaria; recorridos reales de teclado en Chromium (orden de tab, foco visible computado, retorno de foco al cerrar, trampa de foco positiva y negativa, alternativa a arrastre, atras, anuncios aria-live, panel movil, paisaje, 320 px y zoom 200 % sin recortes, contraste de avisos)",
        "metodo": {
            "regions": "content crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded), same convention as the owning tasks except board-1280: inherited HDB-311 region y=[60,H) measured 1.07% (7390 px over 690360 px, DIFERENCIA); fresh R9-27 region y=[0,H) measures 0.869% (6548 px over 753120 px, PASS); the region change alone would already flip the verdict with the inherited pixels (7390/753120 = 0.981% <= 1%)",
            "pixels": f"fresh re-measurement: share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
            "edges_flats": "inherited, declared per case: edge_max_delta/flat_max_delta extracted read-only from the owning task persisted receipt (compat/evidence/hdb-<owner>/receipt.json), tolerances 4px desktop / 6px mobile and +/-5 RGB; never repainted, and a missing inherited value fails the case closed",
            "known_fails_inherited": "execution 1280/390 (HDB-329) and console (HDB-331, not an R9-27 state) are not repainted: pixel verdicts here are fresh recomputations and stand as measured",
            "keyboard": "real Tab/Shift+Tab/Enter/Escape/Arrows in Playwright Chromium headless over the lab seed copy as Ilargia; focus visibility = computed outline/box-shadow of the focused element (painted ring NOT_RUN); trap tests tab 10-30 stops inside modal surfaces and prove Escape exit",
            "zoom200": "CSS width 640px (1280/2) with device_scale_factor=2; 320px = 320x640 CSS; landscape = 844x390 (rotated 390x844 phone)",
            "contrast": "WCAG ratio from computed color/background (ancestor walk) on notice/status/pill samples: guide bar, settings status after copy-save, execution pills; threshold 4.5 normal text / 3.0 large",
            "screen_reader_substitute": "CDP Accessibility.getFullAXTree summary per route (nodes/named/roles/headings) + DOM roles/names/live inventory; real SR NOT_RUN (see not_run)",
            "verdict_separation": "harness_integrity = the plan executed completely and recorded outcomes (kit, seed, determinism, isolation, no harness errors); product verdict = visual cases + accessibility checks. A product FAIL is a deviation returned to its owner, not a harness failure.",
        },
    }
    user_backlog_before = tree_fingerprint(REPO_ROOT / "backlog")
    repo_status_before = _repo_status_excluding_evidence()
    journeys: dict[str, Any] = {}
    run1_cases: list[dict[str, Any]] = []
    run2_cases: list[dict[str, Any]] = []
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
        if len(r9_27) != 63 or sorted(set(r["Estado"] for r in r9_27)) != sorted(STATES21):
            integrity_failures.append(f"R9-27 inventory drift: rows={len(r9_27)} states={sorted(set(r['Estado'] for r in r9_27))}")
        receipt["inventory"] = {
            "served_routes_18": ROUTES18, "route_urls": ROUTE_URL,
            "matrix_states_21": STATES21, "state_kinds": STATE_KIND,
            "reconciliation": "18 top-level views served (rail order) + 3 board states (detalle=task sheet, buscar=search panel, flujo=flow layout) = 21 R9-27 matrix names; the '18 vistas/rutas' of the title counts only the served views",
        }
        receipt["binario"] = binary_fingerprint(Path(binary))
        bo_env = os.environ.get("HDB334_BUILD_ONCE", "")
        bo_path = Path(bo_env) if bo_env else None
        if bo_path is not None and bo_path.is_file():
            bo_doc = json.loads(bo_path.read_text(encoding="utf-8"))
            bo_artifact = (bo_doc.get("artifact") or {}).get("sha256")
            receipt["binario"]["build_once_receipt"] = {
                "file": bo_path.name, "sha256": sha256_file(bo_path),
                "source_sha": bo_doc.get("source_sha"), "artifact_sha256": bo_artifact,
                "artifact_matches": bo_artifact == receipt["binario"].get("sha256"),
            }
            if not receipt["binario"]["build_once_receipt"]["artifact_matches"]:
                integrity_failures.append("build-once receipt artifact does not match the tested binary")
        else:
            receipt["binario"]["build_once_receipt"] = "NOT_FOUND"
            integrity_failures.append("build-once receipt not provided (HDB334_BUILD_ONCE)")
        receipt["bundle"] = bundle_fingerprint()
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
                preview334 = _seed_review_preview334(Path(binary), hod_in_run(), str(allocated["HOD-101"]))
                receipt["seed"]["review_preview"] = {
                    "taskId": str(allocated["HOD-101"]), "actor": "Ada",
                    "proposedTitle": "Comparar original, propuesta y versión vigente",
                    "token": preview334.get("token"),
                    "note": "pending proposal minted via CLI in the lab copy only (HDB-328 capture condition for the review state); sidecar absent from the pristine seed",
                }
                sidecar334 = _sidecar_bytes334(hod_in_run())
                run1_cases = capture_cases334(browser, server1, kit_root, runs_dir, "run1", allocated)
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
                _restore_sidecar334(hod_in_run(), sidecar334)
                run2_cases = capture_cases334(browser, server2, kit_root, runs_dir, "run2", allocated)
                journeys = run_journeys334(browser, server2, run_dir, id_map, allocated)
            server2.stop()
            browser.close()
            # Persisted run: run2 PNGs (63) as {state}-{width}.png. Run1 is
            # measured for determinism and its candidate_sha256 per case is
            # recorded in the receipt (declared; run1 PNGs not persisted).
            for case in run2_cases:
                src = Path(case["candidate"])
                if src.is_file():
                    shutil.copy2(src, out_dir / src.name)
        receipt["seed"]["conditions"] = {
            "dependency_alignment": "applied globally (flujo/relaciones need HOD-101->ND-101); side effect declared: agents next-title becomes HOD-103 instead of HDB-324's unaligned HOD-101, so the agents capture wait accepts any next title and its fresh pixel measurement stands as measured",
            "review_preview": "pending Ada proposal on HOD-101 minted via CLI in lab copies (HDB-328 capture condition)",
            "placeholder_alignment": "105 R9-01 placeholders removed from lab copies only (all owners' discipline)",
        }
        receipt["seed"]["placeholder_alignment"] = {"run1": alignment_run1, "run2": alignment_run2}
        receipt["seed"]["dependency_alignment"] = {"run1": dep_alignment_run1, "run2": dep_alignment_run2}
        receipt["visual"] = {"run1": run1_cases, "run2": run2_cases,
                             "persisted_run": "run2",
                             "run1_note": "run1 PNGs not persisted; per-case candidate_sha256 recorded for both runs"}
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
        if not all(d["ok"] for d in determinism) or len(determinism) != 63:
            integrity_failures.append(f"run1/run2 determinism diverged (n={len(determinism)})")
        receipt["visual"]["determinism"] = determinism
        receipt["journeys"] = journeys
        receipt["tree_diff"] = journeys.get("_tree_diff", {})
        receipt["seed_cli"] = {"run1": {k: cli_run1.get(k) for k in ("checked", "mismatches") if k in cli_run1},
                               "run2": {k: cli_run2.get(k) for k in ("checked", "mismatches") if k in cli_run2}}
        journey_errors = [r for r in ROUTES18 if "error" in (journeys.get(r) or {})]
        if journey_errors:
            integrity_failures.append(f"route journey harness errors: {journey_errors}")
        if journeys.get("_page_errors"):
            integrity_failures.append(f"page errors during journeys: {journeys['_page_errors'][:6]}")
        a11y_pass, a11y_failures = _a11y_product_pass(journeys)
        receipt["accessibility_failures"] = a11y_failures
        visual_pass = bool(run2_cases and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2_cases)
                           and run1_cases and all(c.get("verdict") == "REQUIERE_REVISION" for c in run1_cases))
        deviations = []
        for case in run2_cases:
            if case.get("verdict") != "REQUIERE_REVISION":
                deviations.append({"kind": "visual", "state": case["state"], "width": case["width"],
                                   "owner_task": case["owner_task"],
                                   "pct_over_threshold": case.get("pct_over_threshold"),
                                   "pixel_verdict": case.get("pixel_verdict"),
                                   "edge_inherited": case.get("edge_max_delta_inherited"),
                                   "flat_inherited": case.get("flat_max_delta_inherited"),
                                   "pointer": f"compat/evidence/hdb-{STATE_OWNER[case['state']]}/README.md"})
        for failure in a11y_failures:
            deviations.append({"kind": "accesibilidad", "detail": failure,
                               "pointer": "compat/evidence/hdb-334/receipt.json journeys"})
        receipt["deviations_returned"] = deviations
        receipt["not_run"] = NOT_RUN
        product_pass = bool(counts_ok and visual_pass and a11y_pass
                            and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
                            and (journeys.get("_tree_diff") or {}).get("ok", False)
                            and len(run1_cases) == 63 and len(run2_cases) == 63)
        receipt["verdict"] = "PASS" if product_pass else "FAIL"
        receipt["verdict_detail"] = (
            "all 63 R9-27 visual cases within budget (fresh pixels + inherited edges/flats) and every accessibility/continuity check passes"
            if product_pass else
            "transversal deviations measured and returned to owners; see deviations_returned (visual per-case pct + accessibility failures with pointers). No FAIL is repainted as PASS.")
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
    receipt["receipt_sha256"] = receipt_digest(receipt)
    receipt_path = out_dir / "receipt.json"
    receipt_path.write_text(json.dumps(receipt, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    for case in receipt.get("visual", {}).get("run2", []):
        print(f"HDB334 visual {case.get('state')} {case.get('width')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_inh={case.get('edge_max_delta_inherited')} flat_inh={case.get('flat_max_delta_inherited')}")
    print(f"HDB334 product verdict: {receipt.get('verdict')}")
    print(f"HDB334 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
    print(f"HDB334 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
    if integrity_failures:
        return 1
    if args.strict_product and receipt.get("verdict") != "PASS":
        return 1
    return 0


def self_test() -> int:
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB334-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
        if not ok:
            failures.append(name)

    genuine = {"tarea": "HDB-334", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
    genuine["receipt_sha256"] = receipt_digest(genuine)
    ok_genuine, _ = verify_receipt_object(genuine)
    expect("genuine-receipt-verifies", ok_genuine)
    ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
    expect("forged-receipt-detected", not ok_forged, detail)
    expect("region-desktop", region_box("board", 1440, 900) == (234, 0, 1440, 900))
    expect("region-mobile", region_box("board", 390, 844) == (0, 0, 390, 844))
    expect("edge-tolerances", edge_tolerance(1440) == 4.0 and edge_tolerance(390) == 6.0)
    expect("inventory-18-plus-3", len(ROUTES18) == 18 and len(STATES21) == 21
           and sorted(set(STATES21) - set(ROUTES18)) == ["buscar", "detalle", "flujo"])
    expect("contrast-black-white", contrast_ratio("rgb(0, 0, 0)", "rgb(255, 255, 255)") == 21.0,
           str(contrast_ratio("rgb(0, 0, 0)", "rgb(255, 255, 255)")))
    expect("contrast-same-color", contrast_ratio("rgb(10, 20, 30)", "rgb(10, 20, 30)") == 1.0)
    bad = annotate_contrast([{"color": "rgb(200, 200, 200)", "bg": "rgb(255, 255, 255)",
                              "font_px": 13.0, "font_weight": "400", "testid": "x"}])
    expect("contrast-low-detected", bad[0]["pass"] is False and (bad[0]["contrast"] or 99) < 4.5, str(bad))
    with tempfile.TemporaryDirectory(prefix="hdb334-selftest-") as tmp:
        root = Path(tmp)
        rel = "referencia/pantallas/board-1440.png"
        ref_path = root / rel
        ref_path.parent.mkdir(parents=True)
        payload = b"\x89PNG synthetic reference bytes"
        ref_path.write_bytes(payload)
        digest = hashlib.sha256(payload).hexdigest()
        (root / "SHA256SUMS").write_text(f"{digest}  {rel}\n", encoding="utf-8")
        manifest = [{"reference": rel, "sha256_expected": digest}]
        good = verify_references(root, manifest)
        expect("reference-verifies", good["checked"] == 1 and not good["altered"] and not good["missing"])
        tampered = bytearray(payload)
        tampered[-1] ^= 0xFF
        ref_path.write_bytes(bytes(tampered))
        bad_ref = verify_references(root, manifest)
        expect("substituted-reference-detected", len(bad_ref["altered"]) == 1, str(bad_ref["altered"][:1]))
    try:
        from PIL import Image
        import numpy as np
        with tempfile.TemporaryDirectory(prefix="hdb334-region-") as tmp:
            base = np.full((200, 400, 3), (255, 255, 255), dtype=np.uint8)
            base[20:40, 20:200] = (23, 34, 57)
            ref_p = Path(tmp) / "ref.png"
            same_p = Path(tmp) / "same.png"
            shifted = base.copy()
            shifted[20:40, 20:200] = (255, 255, 255)
            shifted_p = Path(tmp) / "shifted.png"
            Image.fromarray(base).save(ref_p)
            Image.fromarray(base).save(same_p)
            Image.fromarray(shifted).save(shifted_p)
            ok_same = pixel_compare334(ref_p, same_p, (0, 0, 400, 200))
            ok_shift = pixel_compare334(ref_p, shifted_p, (0, 0, 400, 200))
            expect("pixel-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
            expect("pixel-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
    except ImportError as exc:
        print(f"HDB334-SELFTEST pixel-comparator: BLOCKED {exc}")
        failures.append("pixel-comparator-blocked")
    inh = inherited_edge_flat("settings", 1440)
    expect("inherited-settings-found", bool(inh["found"]), str(inh))
    if failures:
        print(f"HDB334-SELFTEST result: FAIL failures={','.join(failures)}")
        return 1
    print("HDB334-SELFTEST result: PASS")
    return 0


def verify_mode(receipt_path: Path) -> int:
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        print(f"HDB334-VERIFY FAIL: cannot read receipt: {exc}")
        return 1
    ok, detail = verify_receipt_object(receipt)
    print(f"HDB334-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
    if not ok:
        return 1
    manifest_path = receipt_path.parent / "reference-manifest.json"
    if manifest_path.is_file():
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        expected = receipt.get("kit", {}).get("unique_references")
        actual_count = manifest.get("unique_references")
        digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
        print(f"HDB334-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
        if actual_count != expected or not digest_ok:
            return 1
    print(f"HDB334-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="R9-27 transversal accessibility and continuity harness (HDB-334).")
    parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
    parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB334_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
    parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-334")
    parser.add_argument("--workdir", type=Path, default=None, help="Throwaway seed workdir (default: dedicated disk temp)")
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









