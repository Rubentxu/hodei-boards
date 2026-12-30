#!/usr/bin/env python3
"""R9-18 catalog and local-API harness and receipt (HDB-327).

Extends the R9 harness family (``hdb326_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the two delivered R9-18 surfaces — the
Agentes page with its Catálogo tab fed by the served discovery
catalog, and the API local drawer over the coordination tab —
over the workspace lab copy. Journeys navigate the agents tabs,
search the catalog, select operations and contrast every field
(id, required inputs, version, effect, availability) against
independent CLI and API discovery on the same binary and store:
the full local profile, the read-only local profile, each
surface, and the hosted CLI profile. The negative journey proves
a write operation under the read-only profile and an operation
absent from the WebMCP surface are never offered as active:
their detail shows the served motive and alternative and holds
no enabled action button. Navigation writes nothing (tree
byte-identical). The catalog count is always derived from the
served documents, never from a client constant; its difference
against the 52-entry prototype photograph is justified with
measured per-profile sets in ``catalog_dump``.

Exit-code contract (no false successes), mirroring HDB-326:

- ``0`` — harness integrity holds (references verify, seed/CLI
  agrees, both capture runs agree, journeys executed, negatives
  detected). The product verdict lives in the receipt;
  ``--strict-product`` also exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):
catalogo and api share the content crop ``x=[234,W)`` desktop /
``x=[0,W)`` mobile, ``y=[0,H)`` (rail R9-02 excluded; the API
drawer and the dimmed page behind it both live inside the crop).

Bands and element slices inside each region derive from DOM
landmarks measured on the prototype rendered locally in this same
Chromium; slice attribution reconciles exactly against the region
total (sum + remainder) for every case.

Modes: full run (default), ``--verify`` and offline ``--self-test``.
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
from hdb309_receipt import WsServer, inter_woff2_fingerprint, served_inter_fingerprint  # noqa: E402
from hdb311_receipt import _pixel_box, _rect_delta, flat_compare  # noqa: E402

STATES = ["catalogo", "api"]
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
RAIL_WIDTH = 234
SURFACE_LABELS = {"cli": "CLI", "mcp": "MCP", "webmcp": "WebMCP"}


def region_box(state: str, width: int, height: int) -> tuple[int, int, int, int]:
    """Delivered region (x0, y0, x1, y1) for a state at a viewport size."""
    # catalogo and api share the content crop; the rail belongs to R9-02.
    if width <= 390:
        return (0, 0, width, height)
    return (RAIL_WIDTH, 0, width, height)

def edge_tolerance(width: int) -> float:
	return 6.0 if width <= 390 else 4.0


def _band_int(landmarks: dict[str, Any], key: str, fallback: int) -> int:
	rect = landmarks.get(key) or {}
	return int(round(float(rect["y"]))) if rect else fallback


def _rect_bottom(rect: dict[str, Any] | None, fallback: int) -> int:
	if not rect:
		return fallback
	return int(round(float(rect["y"]) + float(rect["h"])))


def bands_from_landmarks(state: str, landmarks: dict[str, Any], height: int) -> list[tuple[str, int, int]]:
    """Diagnostic band rows cut at measured prototype landmark tops."""
    if state == "api":
        head_bottom = _rect_bottom(landmarks.get("head"), 68)
        pre_bottom = _rect_bottom(landmarks.get("panel_pre_1"), head_bottom + 200)
        return [
            ("panel_cabecera", 0, head_bottom),
            ("panel_codigo", head_bottom, pre_bottom),
            ("panel_resto", pre_bottom, height),
        ]
    tabs_bottom = _rect_bottom(landmarks.get("tabs_row"), 150)
    note_bottom = _rect_bottom(landmarks.get("note"), tabs_bottom + 80)
    return [
        ("cabecera", 0, tabs_bottom),
        ("buscador_y_nota", tabs_bottom, note_bottom),
        ("lista", note_bottom, height),
    ]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
    """Flat-color sample points derived from measured prototype rects."""
    points: dict[str, tuple[float, float]] = {}
    if state == "api":
        panel = landmarks.get("panel")
        if panel:
            points["panel_paper"] = (panel["x"] + panel["w"] - 30.0, panel["y"] + 12.0)
        head = landmarks.get("head")
        if head:
            points["head_paper"] = (head["x"] + head["w"] / 2.0, head["y"] + 12.0)
    else:
        box = landmarks.get("catalog_box")
        if box:
            points["catalog_paper"] = (box["x"] + 6.0, box["y"] + 6.0)
        tab = landmarks.get("tab_catalog")
        if tab:
            points["tab_activa_tint"] = (tab["x"] + 4.0, tab["y"] + tab["h"] / 2.0)
    return {
        name: (cx, cy)
        for name, (cx, cy) in points.items()
        if 2.0 <= cx <= width - 3.0 and 2.0 <= cy <= height - 3.0
    }


def _one(source: dict[str, Any], key: str) -> list[Any]:
	rect = source.get(key)
	return [rect] if rect else []


def _slice_groups(state: str, proto: dict[str, Any], cand: dict[str, Any]) -> list[tuple[str, list[Any], list[Any]]]:
    """Ordered (name, prototype rects, candidate rects) slice groups."""
    if state == "api":
        groups = [
            ("titulo_panel", _one(proto, "title"), _one(cand, "title")),
            ("cerrar", _one(proto, "close_btn"), _one(cand, "close_btn")),
            ("cabecera_panel", _one(proto, "head"), _one(cand, "head")),
            ("codigo_panel", _one(proto, "panel_pre_1"), _one(cand, "panel_pre_1")),
            ("panel", _one(proto, "panel"), _one(cand, "panel")),
            (
                "fondo",
                _one(proto, "tabs_row") + _one(proto, "api_btn") + _one(proto, "hero_box"),
                _one(cand, "tabs_row") + _one(cand, "api_btn") + _one(cand, "hero_box"),
            ),
        ]
        return [(name, [r for r in rects if r], [r for r in cand_rects if r]) for name, rects, cand_rects in groups]
    groups = [
        ("titulo", _one(proto, "title"), _one(cand, "title")),
        ("pestana_catalogo", _one(proto, "tab_catalog"), _one(cand, "tab_catalog")),
        ("api_local", _one(proto, "api_btn"), _one(cand, "api_btn")),
        ("buscador", _one(proto, "search"), _one(cand, "search")),
        ("perfil", [], _one(cand, "profile_select")),
        ("superficie", _one(proto, "surface_select"), _one(cand, "surface_select")),
        ("conteo", _one(proto, "count"), _one(cand, "count")),
        ("nota", _one(proto, "note"), _one(cand, "note")),
        ("fila_1", _one(proto, "row_1"), _one(cand, "row_1")),
        ("fila_2", _one(proto, "row_2"), _one(cand, "row_2")),
        ("alcance", _one(proto, "scope"), _one(cand, "scope")),
        ("caja", _one(proto, "catalog_box"), _one(cand, "catalog_box")),
    ]
    return [(name, [r for r in rects if r], [r for r in cand_rects if r]) for name, rects, cand_rects in groups]


def element_slice_counts(diff: Any, box: tuple[int, int, int, int], state: str,
                         proto: dict[str, Any], cand: dict[str, Any]) -> dict[str, Any]:
	"""Masked pixel attribution over prototype element rects, in order.

	Each pixel over the threshold is attributed to the first slice group
	whose rounded prototype rects (clipped to the delivered region)
	contain it, so the groups plus the remainder reconcile exactly with
	the region total even where rects overlap. The perfil group has no
	prototype rect by construction (the prototype has no profile
	selector); its candidate rect is recorded and its pixels stay in
	the remainder, declared as such.
	"""
	import numpy as np

	rx0, ry0 = box[0], box[1]
	claimed = np.zeros(diff.shape, dtype=bool)
	out: dict[str, Any] = {}
	total = 0
	for name, proto_rects, cand_rects in _slice_groups(state, proto, cand):
		mask = np.zeros(diff.shape, dtype=bool)
		entries = []
		for rect in proto_rects:
			pixel_box = _pixel_box(rect, box)
			if pixel_box is None:
				entries.append({"prototype_rect": rect, "pixel_box": None, "pixels_over": 0})
				continue
			cx0, cy0 = pixel_box[0] - rx0, pixel_box[1] - ry0
			cx1, cy1 = pixel_box[2] - rx0, pixel_box[3] - ry0
			mask[cy0:cy1, cx0:cx1] = True
			entries.append({"prototype_rect": rect, "pixel_box": pixel_box})
		fresh = mask & ~claimed
		count = int((diff & fresh).sum())
		for entry in entries:
			entry["pixels_over"] = count if len(entries) == 1 else None
		if len(entries) > 1:
			group_claimed = claimed.copy()
			for entry in entries:
				pixel_box = entry["pixel_box"]
				if pixel_box is None:
					entry["pixels_over"] = 0
					continue
				cx0, cy0 = pixel_box[0] - rx0, pixel_box[1] - ry0
				cx1, cy1 = pixel_box[2] - rx0, pixel_box[3] - ry0
				sub = np.zeros(diff.shape, dtype=bool)
				sub[cy0:cy1, cx0:cx1] = True
				entry["pixels_over"] = int((diff & sub & ~group_claimed).sum())
				group_claimed |= sub
		claimed |= mask
		total += count
		out[name] = {"rects": entries, "candidate_rects": cand_rects, "pixels_over": count}
	region_total = int(diff.sum())
	return {
		"method": (
			"pixels with max RGB diff > threshold inside rounded prototype DOM "
			"rects clipped to the delivered region, attributed in slice-group "
			"order with a claimed mask"),
		"groups": out,
		"sum_pixels_over": total,
		"region_pixels_over": region_total,
		"remainder_pixels_over": region_total - total,
		"remainder_note": (
			"El resto no atribuido a rects del prototipo es inferencia causal (desplazamientos "
			"en huecos entre rects, la cabecera compartida sobre el titulo y el selector de "
			"perfil sin rect de prototipo), no medicion del propio slicer; el slicer solo mide los grupos."),
	}


def region_compare327(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str = "catalogo",
                      bands: list[tuple[str, int, int]] | None = None,
                      proto_landmarks: dict[str, Any] | None = None,
                      cand_landmarks: dict[str, Any] | None = None) -> dict[str, Any]:
	"""Pixel diff inside the delivered region, with bands and slices."""
	from PIL import Image
	import numpy as np

	ref = np.asarray(Image.open(reference).convert("RGB")).astype(int)
	cand = np.asarray(Image.open(candidate).convert("RGB")).astype(int)
	x0, y0, x1, y1 = box
	ref_r = ref[y0:y1, x0:x1]
	cand_r = cand[y0:y1, x0:x1]
	if ref_r.shape != cand_r.shape:
		return {"verdict": "DIFERENCIA", "error": f"shape mismatch ref={ref_r.shape} cand={cand_r.shape}"}
	diff = np.abs(ref_r - cand_r).max(axis=2) > PIXEL_THRESHOLD_RGB
	pct = float(diff.mean() * 100.0) if diff.size else 0.0
	band_stats: dict[str, Any] = {}
	if bands:
		for name, by0, by1 in bands:
			sub = diff[max(0, by0 - y0): max(0, by1 - y0), :]
			band_stats[name] = {
				"y0": by0, "y1": by1,
				"pct_over_threshold": round(float(sub.mean() * 100.0), 3) if sub.size else 0.0,
				"pixels_over": int(sub.sum()),
			}
	ys, xs = np.where(diff)
	outlier = None
	if len(ys):
		outlier = {
			"bbox_region": [int(xs.min() + x0), int(ys.min() + y0), int(xs.max() + x0), int(ys.max() + y0)],
			"pixels": int(len(ys)),
		}
	slices = None
	if proto_landmarks is not None and cand_landmarks is not None:
		slices = element_slice_counts(diff, box, state, proto_landmarks, cand_landmarks)
	return {
		"verdict": "REQUIERE_REVISION" if pct <= MAX_PCT_OVER else "DIFERENCIA",
		"pct_over_threshold": round(pct, 3),
		"pixels_over": int(diff.sum()),
		"region_pixels": int(diff.size),
		"region_box": list(box),
		"bands": band_stats,
		"element_slices": slices,
		"outlier_bbox": outlier,
	}


# scope/note/catalog_box stay out of the catalogo edge scope: the
# scope sentence and the note are served-data text of different
# length, and the box height follows them; all three are measured
# in slices. panel_pre_1 and the api title stay out of the api
# edge scope: the pre height is the served example count (2 lines
# vs the prototype 4-line demonstration) and the title rect width
# is the served heading text («API local» vs «Automatizar el
# laboratorio»); both are measured in slices.
CATALOGO_EDGE_KEYS = (
    "title", "tabs_row", "tab_catalog", "api_btn", "search",
    "surface_select", "count", "row_1", "row_2",
)

API_EDGE_KEYS = (
    "panel", "head", "close_btn",
)

def edge_compare327(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


PROTO_CATALOGO_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const ws = document.querySelector('#workspace') || document.body;
  const main = document.querySelector('#mainContent') || ws;
  const byText = (root, t, sel='button') => Array.from(root.querySelectorAll(sel)).find(e => (e.textContent || '').includes(t)) || null;
  const tabCat = byText(main, 'Catálogo');
  const tabs = tabCat ? tabCat.parentElement : null;
  const list = main.querySelector('.agCatalog');
  const rows = list ? list.querySelectorAll('button') : [];
  const noteEl = Array.from(main.querySelectorAll('div')).find(e => (e.textContent || '').trim().startsWith('Contratos v1')) || null;
  const scopeEl = Array.from(main.querySelectorAll('span')).find(e => (e.textContent || '').includes('Simulación local')) || null;
  return {
    title: rect(ws.querySelector('h1')),
    tabs_row: rect(tabs),
    tab_catalog: rect(tabCat),
    api_btn: rect(byText(main, 'API local')),
    scope: rect(scopeEl),
    catalog_box: rect(list ? list.closest('.box') : null),
    search: rect(document.querySelector('#agSearch')),
    surface_select: rect(document.querySelector('#agSurface')),
    count: rect(document.querySelector('#agCount')),
    note: rect(noteEl),
    row_1: rect(rows[0] || null),
    row_2: rect(rows[1] || null),
  };
}
"""

CAND_CATALOGO_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const root = byId('studio-agents');
  const rows = document.querySelectorAll('[data-testid="studio-agents-catalog-row"]');
  return {
    title: rect(root ? root.querySelector('h1') : null),
    tabs_row: rect(byId('studio-agents-tab-coordination') ? byId('studio-agents-tab-coordination').parentElement : null),
    tab_catalog: rect(byId('studio-agents-tab-catalog')),
    api_btn: rect(byId('studio-agents-api')),
    scope: rect(byId('studio-agents-scope')),
    catalog_box: rect(byId('studio-agents-catalog')),
    search: rect(byId('studio-agents-catalog-search')),
    profile_select: rect(byId('studio-agents-catalog-profile')),
    surface_select: rect(byId('studio-agents-catalog-surface')),
    count: rect(byId('studio-agents-catalog-count')),
    note: rect(byId('studio-agents-catalog-note')),
    row_1: rect(rows[0] || null),
    row_2: rect(rows[1] || null),
  };
}
"""


PROTO_API_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const panel = document.querySelector('#panel');
  const byText = (root, t, sel='button') => root ? Array.from(root.querySelectorAll(sel)).find(e => (e.textContent || '').includes(t)) || null : null;
  const ws = document.querySelector('#workspace') || document.body;
  const main = document.querySelector('#mainContent') || ws;
  const tabCoord = byText(main, 'Coordinación');
  return {
    panel: rect(panel),
    head: rect(document.querySelector('#modalhead') || (panel ? panel.firstElementChild : null)),
    title: rect(document.querySelector('#modalTitle') || (panel ? panel.querySelector('h2') : null)),
    close_btn: rect(byText(panel, 'Cerrar')),
    panel_pre_1: rect(panel ? panel.querySelector('pre') : null),
    page_title: rect(ws.querySelector('h1')),
    tabs_row: rect(tabCoord ? tabCoord.parentElement : null),
    api_btn: rect(byText(main, 'API local')),
    hero_box: rect(main.querySelector('.agHero')),
  };
}
"""

CAND_API_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const panel = byId('studio-agents-api-panel');
  const head = panel ? panel.firstElementChild : null;
  const root = byId('studio-agents');
  return {
    panel: rect(panel),
    head: rect(head),
    title: rect(head ? head.querySelector('strong') : null),
    close_btn: rect(byId('studio-agents-api-close')),
    panel_pre_1: rect(panel ? panel.querySelector('pre') : null),
    page_title: rect(root ? root.querySelector('h1') : null),
    tabs_row: rect(byId('studio-agents-tab-coordination') ? byId('studio-agents-tab-coordination').parentElement : null),
    api_btn: rect(byId('studio-agents-api')),
    hero_box: rect(byId('studio-agents-hero')),
  };
}
"""


def _proto_open_agents(page: Any) -> None:
    nav = page.locator("#rail button", has_text="Agentes").first
    if not nav.is_visible():
        page.locator("#topbar button", has_text="Menú").first.click(timeout=10000)
        page.wait_for_timeout(500)
    nav.click(timeout=10000)
    page.wait_for_selector(".agPane", timeout=10000)
    page.wait_for_timeout(800)


def _proto_open_catalogo(page: Any) -> None:
    _proto_open_agents(page)
    page.locator("#mainContent button", has_text="Catálogo").first.click(timeout=10000)
    page.wait_for_selector(".agCatalog button", timeout=10000)
    page.wait_for_timeout(800)


def _proto_open_api(page: Any) -> None:
    _proto_open_agents(page)
    page.locator("#mainContent button", has_text="API local").first.click(timeout=10000)
    page.wait_for_selector("#panel pre", timeout=10000)
    page.wait_for_timeout(800)


def _reference_path(kit_root: Path, state: str, width: int) -> Path:
    return kit_root / "referencia" / "estados" / f"{state}-{width}.png"


def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
    """Render the kit prototype states locally: landmarks and raster check."""
    html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
    outdir = workdir / "proto-local"
    outdir.mkdir(parents=True, exist_ok=True)
    landmarks: dict[str, Any] = {}
    screenshots: dict[str, Path] = {}
    openers = {
        "catalogo": (_proto_open_catalogo, PROTO_CATALOGO_LANDMARKS_JS),
        "api": (_proto_open_api, PROTO_API_LANDMARKS_JS),
    }
    catalog_dump: dict[str, Any] = {}
    for width, height in VIEWPORTS:
        for state, (opener, landmarks_js) in openers.items():
            page = browser.new_page(viewport={"width": width, "height": height}, locale="en-US",
                                    timezone_id="Europe/Madrid", color_scheme="light")
            try:
                page.clock.set_fixed_time(FIXED_TIME_UTC)
            except Exception:
                pass
            page.goto(html.as_uri())
            page.wait_for_selector(".taskcard", timeout=30000)
            page.wait_for_timeout(800)
            opener(page)
            page.evaluate("document.fonts.ready")
            landmarks[f"{state}-{width}"] = page.evaluate(landmarks_js)
            if width == 1440 and state == "catalogo":
                try:
                    catalog_dump = page.evaluate(
                        "() => (typeof catalog !== 'undefined' ? catalog : null)"
                    ) or {}
                except Exception:
                    catalog_dump = {}
            shot = outdir / f"{state}-{width}.png"
            page.screenshot(path=str(shot), animations="disabled")
            screenshots[f"{state}-{width}"] = shot
            page.close()
    same_rasterizer: dict[str, Any] = {}
    for key, shot in screenshots.items():
        state, width_s = key.rsplit("-", 1)
        width = int(width_s)
        height = 900 if width == 1440 else 720 if width == 1280 else 844
        box = region_box(state, width, height)
        reference = _reference_path(kit_root, state, width)
        cmp_result = region_compare327(reference, shot, box, state)
        same_rasterizer[key] = {
            "pct_over_threshold": cmp_result.get("pct_over_threshold"),
            "pixels_over": cmp_result.get("pixels_over"),
            "region_pixels": cmp_result.get("region_pixels"),
        }
    return {"landmarks": landmarks, "screenshots": screenshots,
            "same_rasterizer": same_rasterizer, "prototype_catalog": catalog_dump}


def _control_inventory(state: str, proto: dict[str, Any], cand: dict[str, Any],
                       box: tuple[int, int, int, int]) -> dict[str, Any]:
    """Measured absent/outside-region inventory per case.

    Absent = prototype rect present while the candidate landmark is null.
    Outside-region = candidate rect crossing the delivered region box
    (scrollable content below the fold lands here; it is not a clipped
    control, it is simply not in the captured viewport).
    """
    absent: list[str] = []
    for key, proto_val in proto.items():
        if proto_val is None:
            continue
        if cand.get(key) is None:
            absent.append(key)
    if state == "api":
        interactive = {"close_btn", "api_btn"}
    else:
        interactive = {"search", "surface_select", "count", "row_1", "row_2", "api_btn", "tab_catalog"}
    interactive_absent = [key for key in absent if key in interactive]
    outside: list[str] = []
    for key, cand_val in cand.items():
        if cand_val and (cand_val["x"] < box[0] or cand_val["y"] < box[1]
                         or cand_val["x"] + cand_val["w"] > box[2] or cand_val["y"] + cand_val["h"] > box[3]):
            outside.append(key)
    return {
        "absent_candidate_vs_prototype": absent,
        "absent_interactive_controls": interactive_absent,
        "candidate_rects_outside_region": outside,
    }


def _wait_catalog_loaded(page: Any) -> None:
    page.wait_for_selector('[data-testid="studio-agents-catalog-row"]', timeout=30000)
    page.wait_for_function(
        "() => { const c = document.querySelector('[data-testid=\"studio-agents-catalog-count\"]'); "
        "const t = (c && c.textContent) || ''; return t.trim() !== '' && !t.startsWith('0 '); }",
        timeout=30000,
    )


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
    """Capture the six Visual.csv R9-18 cases (catalogo/api x 3 sizes)."""
    cases: list[dict[str, Any]] = []
    outdir = runs_dir / run_label
    outdir.mkdir(parents=True, exist_ok=True)
    for width, height in VIEWPORTS:
        context = browser.new_context(viewport={"width": width, "height": height}, locale="en-US",
                                      timezone_id="Europe/Madrid", color_scheme="light")
        context.add_init_script(
            "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
            "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
        )
        for state in STATES:
            page = context.new_page()
            try:
                page.clock.set_fixed_time(FIXED_TIME_UTC)
            except Exception:
                pass
            page.goto(server.address + "/projects/hod/agents")
            page.wait_for_selector('[data-testid="studio-agents-tab-catalog"]', timeout=30000)
            if state == "catalogo":
                page.locator('[data-testid="studio-agents-tab-catalog"]').click(timeout=10000)
                _wait_catalog_loaded(page)
            else:
                page.wait_for_selector('[data-testid="studio-agents-hero"]', timeout=30000)
                page.locator('[data-testid="studio-agents-api"]').click(timeout=10000)
                page.wait_for_selector('[data-testid="studio-agents-api-panel"]', timeout=10000)
                page.wait_for_selector('[data-testid="studio-agents-api-panel"] pre', timeout=10000)
            page.wait_for_timeout(900)
            page.evaluate("document.fonts.ready")
            shot = outdir / f"{state}-{width}.png"
            page.screenshot(path=str(shot), animations="disabled")
            landmarks_js = CAND_API_LANDMARKS_JS if state == "api" else CAND_CATALOGO_LANDMARKS_JS
            cand_landmarks = page.evaluate(landmarks_js)
            proto_landmarks = proto["landmarks"][f"{state}-{width}"]
            bands = bands_from_landmarks(state, proto_landmarks, height)
            reference = _reference_path(kit_root, state, width)
            box = region_box(state, width, height)
            pixels = region_compare327(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
            edge_keys = API_EDGE_KEYS if state == "api" else CATALOGO_EDGE_KEYS
            edges = edge_compare327(proto_landmarks, cand_landmarks, width, edge_keys)
            flats = flat_compare(reference, shot, flat_points(state, proto_landmarks, width, height))
            verdict = ("REQUIERE_REVISION"
                       if pixels.get("verdict") == "REQUIERE_REVISION" and edges["pass"] and flats["pass"]
                       else "DIFERENCIA")
            cases.append({
                "state": state, "width": width, "height": height,
                "reference": str(reference.relative_to(kit_root)),
                "candidate": str(shot),
                "verdict": verdict,
                "pct_over_threshold": pixels.get("pct_over_threshold"),
                "pixels_over": pixels.get("pixels_over"),
                "region_pixels": pixels.get("region_pixels"),
                "region_box": list(box),
                "bands": pixels.get("bands", {}),
                "element_slices": pixels.get("element_slices"),
                "outlier_bbox": pixels.get("outlier_bbox"),
                "edge_max_delta": edges["max_delta"],
                "edge_tolerance_px": edges["tolerance_px"],
                "edge_pass": edges["pass"],
                "edge_deltas": edges["deltas"],
                "flat_max_delta": flats["max_delta"],
                "flat_pass": flats["pass"],
                "flat_points": flats["points"],
                "candidate_landmarks": cand_landmarks,
                "control_inventory": _control_inventory(state, proto_landmarks, cand_landmarks, box),
            })
            page.close()
        context.close()
    return cases


def _run_cli(binary: Path, cwd: Path, args: list[str], env_extra: dict[str, str] | None = None) -> tuple[int, str]:
	proc = subprocess.run(
		[str(binary), *args], cwd=str(cwd), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
		text=True, check=False, timeout=120,
		env={**os.environ, **(env_extra or {})},
	)
	return proc.returncode, (proc.stdout + proc.stderr)


def _cli_json(binary: Path, cwd: Path, args: list[str], env_extra: dict[str, str] | None = None) -> dict[str, Any]:
	code, out = _run_cli(binary, cwd, args, env_extra)
	if code != 0:
		raise RuntimeError(f"CLI {args} rc={code}: {out.strip()[:300]}")
	return json.loads(out)


def _cli_discover(binary: Path, cwd: Path, permission: str | None = None,
                  surface: str | None = None, hosted: bool = False) -> dict[str, Any]:
	args = ["capabilities", "discover", "--json"]
	if permission:
		args += ["--permission", permission]
	if surface:
		args += ["--surface", surface]
	return _cli_json(binary, cwd, args, {"HODEI_BOARDS_HOSTED_MODE": "1"} if hosted else None)


def _api_get(server: WsServer, path: str) -> tuple[int, dict[str, Any]]:
	try:
		with urllib.request.urlopen(server.address + path, timeout=20) as resp:
			return resp.status, json.loads(resp.read().decode("utf-8"))
	except urllib.error.HTTPError as exc:
		body = exc.read().decode("utf-8", errors="replace")
		try:
			return exc.code, json.loads(body)
		except Exception:
			return exc.code, {"raw": body[:300]}


def _tree_snapshot_workspace(workspace_copy: Path) -> dict[str, str]:
	"""SHA-256 of every file in a workspace copy, backlog-relative.

	Skips lock/cache/dotfile internals the same way the harness
	family does (``*.lock``, ``cache/``, ``backlog/.`` entries), so a
	comparable before/after proves exactly what navigation wrote.
	"""
	out: dict[str, str] = {}
	if not workspace_copy.is_dir():
		return out
	for path in sorted(workspace_copy.rglob("*")):
		if not path.is_file():
			continue
		rel = path.relative_to(workspace_copy).as_posix()
		if rel.endswith(".lock") or "/cache/" in rel or "/backlog/." in rel or rel.startswith("backlog/."):
			continue
		if rel == "id-map.json" or rel.endswith("server.log"):
			continue
		out[rel] = hashlib.sha256(path.read_bytes()).hexdigest()
	return out


def _changed_keys(before: dict[str, str], after: dict[str, str]) -> list[str]:
	return sorted(k for k in set(before) | set(after) if before.get(k) != after.get(k))


def _cap_by_id(doc: dict[str, Any]) -> dict[str, Any]:
	return {c.get("id"): c for c in doc.get("capabilities", [])}


def _proto_catalog_rows(proto_catalog: Any) -> list[list[Any]]:
	if isinstance(proto_catalog, list) and proto_catalog and all(
		isinstance(r, list) and len(r) >= 13 for r in proto_catalog
	):
		return proto_catalog
	return []


def catalog_dump(server: WsServer, binary: Path, master: Path, id_map: dict[str, Any],
                 proto_catalog: Any, kit_root: Path) -> dict[str, Any]:
    """Served catalog vs prototype photograph, by independent channels.

    CLI discover (local full, read-only, per surface, hosted) and
    API discover on the same binary must agree capability by
    capability; the prototype catalog dumped from the locally
    rendered kit page supplies the 52-entry photograph to justify
    against. Counts are always the served ones.
    """
    hod_dir = master / id_map["projects"]["HOD"]["dir"]
    cli_full = _cli_discover(binary, hod_dir)
    cli_read = _cli_discover(binary, hod_dir, permission="read")
    cli_write = _cli_discover(binary, hod_dir, permission="write")
    cli_surfaces = {s: _cli_discover(binary, hod_dir, surface=s) for s in ("cli", "mcp", "webmcp")}
    cli_hosted = _cli_discover(binary, hod_dir, hosted=True)
    api_full_status, api_full = _api_get(server, "/projects/hod/api/capabilities/discover")
    _, api_read = _api_get(server, "/projects/hod/api/capabilities/discover?permission=read")
    _, api_webmcp = _api_get(server, "/projects/hod/api/capabilities/discover?surface=webmcp")

    def caps_equal(a: dict[str, Any], b: dict[str, Any]) -> bool:
        return a.get("capabilities") == b.get("capabilities") and a.get("count") == b.get("count")

    rows = _proto_catalog_rows(proto_catalog)
    proto_ids: list[str] = []
    proto_channels: dict[str, list[str]] = {}
    channel_names = ["CLI", "MCP", "WebMCP", "SDK", "API"]
    if rows:
        for r in rows:
            proto_ids.append(str(r[0]))
            proto_channels[str(r[0])] = [
                name for name, val in zip(channel_names, r[8:13])
                if val not in ("—", "Sin mapear", "", None)
            ]
    else:
        html = (kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html").read_text(
            encoding="utf-8", errors="replace")
        proto_ids = re.findall(r'\["([a-z][a-z0-9_.-]*\.[a-z0-9_.-]+)",\s*"\d+"', html)
    served_ids = [c.get("id") for c in cli_full.get("capabilities", [])]
    served_by_id = _cap_by_id(cli_full)
    pill_diffs: list[dict[str, Any]] = []
    for cap_id in served_ids:
        if cap_id not in proto_channels:
            continue
        served_labels = [SURFACE_LABELS[k] for k in (served_by_id[cap_id].get("handles") or {})]
        if served_labels != proto_channels[cap_id]:
            pill_diffs.append({
                "id": cap_id,
                "prototype_channels": proto_channels[cap_id],
                "served_handles": served_labels,
            })
    return {
        "method": "CLI capabilities discover (local/read/write/hosted/surfaces) + API GET /api/capabilities/discover on the same binary and store; prototype catalog dumped from the locally rendered kit page (catalog global, fallback HTML id scan)",
        "cli_api_full_equal": bool(api_full_status == 200 and caps_equal(cli_full, api_full)),
        "cli_api_read_equal": caps_equal(cli_read, api_read),
        "cli_api_webmcp_equal": caps_equal(cli_surfaces["webmcp"], api_webmcp),
        "served": {
            "local_full_count": cli_full.get("count"),
            "local_read_count": cli_read.get("count"),
            "local_write_only_count": cli_write.get("count"),
            "hosted_count": cli_hosted.get("count"),
            "hosted_profile": cli_hosted.get("profile"),
            "surface_counts": {s: d.get("count") for s, d in cli_surfaces.items()},
            "catalog_version": cli_full.get("catalogVersion"),
            "uncatalogued_gaps": [g.get("area") for g in cli_full.get("uncataloguedGaps", [])],
            "ids": served_ids,
        },
        "prototype_photograph": {
            "count": len(proto_ids),
            "ids": proto_ids,
            "channels_dumped": bool(rows),
        },
        "justification_vs_52": {
            "only_in_prototype": sorted(set(proto_ids) - set(served_ids)),
            "only_in_served": sorted(set(served_ids) - set(proto_ids)),
            "same_id_set": set(proto_ids) == set(served_ids),
            "same_order": proto_ids == served_ids,
            "pill_diffs_vs_prototype": pill_diffs,
            "pill_diff_count": len(pill_diffs),
            "note": (
                "El conteo visible sale siempre de discover servido (local completo = "
                f"{cli_full.get('count')}); el 52 del prototipo es su fotografia de catalogo. "
                f"Por perfil servido: solo lectura {cli_read.get('count')}, hospedado "
                f"{cli_hosted.get('count')}, superficies " +
                ", ".join(f"{s} {d.get('count')}" for s, d in cli_surfaces.items()) +
                ". Los distintivos SDK/API del prototipo no tienen handle en el catalogo "
                "Rust (handles cli/mcp/webmcp), de ahi las diferencias de filas medidas."
            ),
        },
    }


def _cli_describe(binary: Path, cwd: Path, cap_id: str, permission: str | None = None,
                  surface: str | None = None, hosted: bool = False) -> tuple[int, dict[str, Any]]:
	args = ["capabilities", "describe", cap_id, "--json"]
	if permission:
		args += ["--permission", permission]
	if surface:
		args += ["--surface", surface]
	code, out = _run_cli(binary, cwd, args, {"HODEI_BOARDS_HOSTED_MODE": "1"} if hosted else None)
	try:
		return code, json.loads(out)
	except Exception:
		raise RuntimeError(f"CLI describe {cap_id} rc={code} unparsable: {out.strip()[:300]}")


def _open_catalog(page: Any, server: WsServer) -> None:
    page.goto(server.address + "/projects/hod/agents")
    page.wait_for_selector('[data-testid="studio-agents-tab-catalog"]', timeout=30000)
    page.locator('[data-testid="studio-agents-tab-catalog"]').click(timeout=10000)
    _wait_catalog_loaded(page)
    page.wait_for_timeout(500)


def _catalog_rows(page: Any) -> list[dict[str, Any]]:
    return page.evaluate(
        """() => Array.from(document.querySelectorAll('[data-testid="studio-agents-catalog-row"]')).map(r => ({
            id: r.getAttribute('data-capability-id'),
            text: (r.textContent || '').trim(),
            pills: Array.from(r.querySelectorAll('.studio-pill')).map(p => (p.textContent || '').trim()),
            pressed: r.getAttribute('aria-pressed'),
        }))"""
    )


def _detail_fields(page: Any) -> dict[str, str]:
    pairs = page.evaluate(
        """() => Array.from(document.querySelectorAll('[data-testid="studio-agents-catalog-detail"] .studio-agents-diff')).map(row => {
            const cells = row.querySelectorAll(':scope > span');
            return [(cells[0]?.textContent || '').trim(), (cells[1]?.textContent || '').trim()];
        })"""
    )
    return {label: value for label, value in pairs}


def _expected_detail_fields(cap: dict[str, Any], status: str, reason: str, http_status: int) -> dict[str, str]:
    inp = cap.get("input") or {}
    handles = cap.get("handles") or {}
    fields = {
        "Resultado": cap.get("output") or "",
        "Descripción": cap.get("description") or "",
        "Entradas mínimas": ", ".join(inp.get("required") or []) or "—",
        "Campos": ", ".join(inp.get("properties") or []) or "—",
        "Permiso": cap.get("permission") or "",
        "Efecto": cap.get("effects") or "",
        "Versión": f"v{cap.get('version')}",
        "Idempotente": "Sí" if cap.get("idempotent") else "No",
        "Sin conexión": "Sí" if cap.get("offline") else "No",
        "CLI": handles.get("cli", "—"),
        "MCP": handles.get("mcp", "—"),
        "WebMCP": handles.get("webmcp", "—"),
        "Disponibilidad": f"{status} ({reason}, HTTP {http_status})",
    }
    if inp.get("conditionalProperties"):
        note = inp.get("conditionalNote", "")
        fields["Condicionales"] = ", ".join(inp["conditionalProperties"]) + (f" — {note}" if note else "")
    if cap.get("cliHelp"):
        fields["Ayuda CLI"] = " ".join(cap["cliHelp"])
    return fields


def _select_and_wait_detail(page: Any, cap_id: str, http_status: int) -> None:
    page.locator(f'[data-testid="studio-agents-catalog-row"][data-capability-id="{cap_id}"]').click(timeout=10000)
    page.wait_for_selector('[data-testid="studio-agents-catalog-detail"]', timeout=10000)
    page.wait_for_function(
        "(code) => (document.querySelector('[data-testid=\"studio-agents-catalog-detail\"]')?.textContent || '').includes('HTTP ' + code)",
        arg=http_status, timeout=15000,
    )
    page.wait_for_timeout(300)


def run_journeys(browser: Any, server: WsServer, binary: Path, workspace_copy: Path,
                 id_map: dict[str, Any]) -> dict[str, Any]:
    """Real R9-18 journeys over the Agentes catalog and local-API drawer.

    Every UI claim is contrasted against independent CLI and API
    discovery/describe on the same binary and store. The tree
    snapshot proves navigation writes nothing.
    """
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    tree_before = _tree_snapshot_workspace(workspace_copy)
    page_errors: list[str] = []
    journeys: dict[str, Any] = {}

    def record(name: str, fn: Any) -> None:
        try:
            checks, detail = fn()
            journeys[name] = {
                "result": "PASS" if checks and all(checks.values()) else "FAIL",
                "checks": checks,
                "detail": detail,
            }
        except Exception as exc:  # noqa: BLE001
            journeys[name] = {
                "result": "FAIL",
                "checks": {},
                "error": f"{type(exc).__name__}: {exc}"[:800],
            }

    context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
                                  timezone_id="Europe/Madrid", color_scheme="light")
    context.add_init_script(
        "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
        "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
    )
    context.on("pageerror", lambda exc: page_errors.append(str(exc)[:300]))

    def new_page(ctx: Any = None) -> Any:
        page = (ctx or context).new_page()
        try:
            page.clock.set_fixed_time(FIXED_TIME_UTC)
        except Exception:
            pass
        return page

    def j_catalogo() -> tuple[dict[str, bool], dict[str, Any]]:
        page = new_page()
        try:
            cli_full = _cli_discover(binary, hod_dir)
            by_id = _cap_by_id(cli_full)
            _open_catalog(page, server)
            tab_text = page.locator('[data-testid="studio-agents-tab-catalog"]').inner_text()
            count_text = page.locator('[data-testid="studio-agents-catalog-count"]').inner_text()
            rows = _catalog_rows(page)
            titles_ok = all(
                r["text"].startswith(f"{r['id']} · {by_id[r['id']]['title']}")
                for r in rows
            )
            pills_ok = all(
                r["pills"] == [SURFACE_LABELS[k] for k in (by_id[r["id"]].get("handles") or {})]
                for r in rows
            )
            _select_and_wait_detail(page, "task.edit", 200)
            api_status, api_doc = _api_get(
                server, "/projects/hod/api/capabilities/describe?id=task.edit&actor=Ilargia")
            cli_rc, cli_doc = _cli_describe(binary, hod_dir, "task.edit")
            expected_edit = _expected_detail_fields(
                api_doc["capability"], api_doc["status"], api_doc["reason"], api_status)
            detail_edit_ok = _detail_fields(page) == expected_edit
            _select_and_wait_detail(page, "capabilities.describe", 200)
            api2_status, api2_doc = _api_get(
                server, "/projects/hod/api/capabilities/describe?id=capabilities.describe&actor=Ilargia")
            expected_desc = _expected_detail_fields(
                api2_doc["capability"], api2_doc["status"], api2_doc["reason"], api2_status)
            detail_desc_ok = _detail_fields(page) == expected_desc
            enabled_in_detail = page.locator(
                '[data-testid="studio-agents-catalog-detail"] button:not([disabled])').count()
            return {
                "tab_count_matches_cli": tab_text == f"Catálogo · {cli_full['count']}",
                "count_text_matches_cli": count_text == f"{cli_full['count']} capacidades",
                "rows_ids_order_equal_cli": [r["id"] for r in rows] == [c["id"] for c in cli_full["capabilities"]],
                "rows_titles_equal_cli": titles_ok,
                "rows_pills_equal_handles": pills_ok,
                "no_unavailable_rows_in_full": all("No disponible" not in r["pills"] for r in rows),
                "detail_task_edit_matches_api": detail_edit_ok,
                "detail_task_edit_cli_api_agree": bool(
                    cli_doc.get("status") == api_doc.get("status")
                    and cli_doc.get("reason") == api_doc.get("reason")
                    and cli_doc.get("capability") == api_doc.get("capability")
                    and cli_rc == 0 and api_status == 200),
                "detail_capabilities_describe_matches_api": detail_desc_ok,
                "detail_has_no_execute_button": enabled_in_detail == 0,
            }, {
                "tab_text": tab_text, "count_text": count_text, "rows": len(rows),
                "task_edit_required": (by_id.get("task.edit") or {}).get("input", {}).get("required"),
                "task_edit_effects": (by_id.get("task.edit") or {}).get("effects"),
                "enabled_buttons_in_detail": enabled_in_detail,
            }
        finally:
            page.close()

    def j_busqueda() -> tuple[dict[str, bool], dict[str, Any]]:
        page = new_page()
        try:
            cli_full = _cli_discover(binary, hod_dir)
            _open_catalog(page, server)

            def expected_ids(query: str) -> list[str]:
                q = query.strip().lower()
                out = []
                for cap in cli_full["capabilities"]:
                    hay = " ".join([
                        cap["id"], cap["title"], cap["description"], cap["permission"], cap["effects"],
                        *[(v) for v in (cap.get("handles") or {}).values()],
                    ]).lower()
                    if q in hay:
                        out.append(cap["id"])
                return out

            search = page.locator('[data-testid="studio-agents-catalog-search"]')
            search.fill("task.edit")
            page.wait_for_timeout(700)
            ids_edit = [r["id"] for r in _catalog_rows(page)]
            count_edit = page.locator('[data-testid="studio-agents-catalog-count"]').inner_text()
            search.fill("zzz-sin-resultados")
            page.wait_for_timeout(700)
            ids_none = [r["id"] for r in _catalog_rows(page)]
            count_none = page.locator('[data-testid="studio-agents-catalog-count"]').inner_text()
            search.fill("")
            page.wait_for_timeout(700)
            ids_restored = [r["id"] for r in _catalog_rows(page)]
            return {
                "search_task_edit_matches_cli_haystack": ids_edit == expected_ids("task.edit"),
                "search_count_matches": count_edit == f"{len(expected_ids('task.edit'))} capacidades",
                "search_without_results_empty": ids_none == [] and count_none == "0 capacidades",
                "search_clear_restores": ids_restored == [c["id"] for c in cli_full["capabilities"]],
            }, {"ids_task_edit": ids_edit, "count_none": count_none, "restored": len(ids_restored)}
        finally:
            page.close()

    record("catalogo_completo_y_detalle", j_catalogo)
    record("busqueda_y_restauracion", j_busqueda)

    def j_perfil_denied() -> tuple[dict[str, bool], dict[str, Any]]:
        page = new_page()
        try:
            cli_read = _cli_discover(binary, hod_dir, permission="read")
            cli_full = _cli_discover(binary, hod_dir)
            read_ids = {c["id"] for c in cli_read["capabilities"]}
            _open_catalog(page, server)
            page.locator('[data-testid="studio-agents-catalog-profile"]').select_option("read")
            page.wait_for_function(
                "(expected) => (document.querySelector('[data-testid=\"studio-agents-catalog-count\"]')?.textContent || '') === expected",
                arg=f"{cli_read['count']} capacidades", timeout=15000,
            )
            page.wait_for_timeout(500)
            rows = _catalog_rows(page)
            ui_unavailable = {r["id"] for r in rows if "No disponible" in r["pills"]}
            ui_available = {r["id"] for r in rows if "No disponible" not in r["pills"]}
            _select_and_wait_detail(page, "task.edit", 403)
            banner = page.locator('[data-testid="studio-agents-catalog-unavailable"]').inner_text()
            api_status, api_doc = _api_get(
                server, "/projects/hod/api/capabilities/describe?id=task.edit&permission=read&actor=Ilargia")
            cli_rc, cli_doc = _cli_describe(binary, hod_dir, "task.edit", permission="read")
            expected = _expected_detail_fields(
                api_doc["capability"], api_doc["status"], api_doc["reason"], api_status)
            enabled_in_detail = page.locator(
                '[data-testid="studio-agents-catalog-detail"] button:not([disabled])').count()
            return {
                "read_count_matches_cli": page.locator(
                    '[data-testid="studio-agents-catalog-count"]').inner_text() == f"{cli_read['count']} capacidades",
                "unavailable_ids_match_cli_diff": ui_unavailable == ({c["id"] for c in cli_full["capabilities"]} - read_ids),
                "available_ids_match_cli_read": ui_available == read_ids,
                "banner_motive_permission_denied": bool(
                    "No disponible en este perfil" in banner
                    and "permission-denied" in banner and "HTTP 403" in banner),
                "banner_alternative_present": "Local completo" in banner,
                "api_describe_denied": bool(
                    api_status == 403 and api_doc.get("status") == "denied"
                    and api_doc.get("reason") == "permission-denied"
                    and (api_doc.get("capability") or {}).get("id") == "task.edit"),
                "cli_describe_denied_agrees": bool(
                    cli_rc == 1 and cli_doc.get("status") == "denied"
                    and cli_doc.get("reason") == "permission-denied"
                    and cli_doc.get("capability") == api_doc.get("capability")),
                "detail_fields_match_denied_api": _detail_fields(page) == expected,
                "no_enabled_action_in_denied_detail": enabled_in_detail == 0,
            }, {
                "read_count": cli_read["count"],
                "unavailable_count": len(ui_unavailable),
                "banner": banner[:400],
                "enabled_buttons_in_detail": enabled_in_detail,
            }
        finally:
            page.close()

    def j_superficie() -> tuple[dict[str, bool], dict[str, Any]]:
        page = new_page()
        try:
            cli_webmcp = _cli_discover(binary, hod_dir, surface="webmcp")
            cli_full = _cli_discover(binary, hod_dir)
            full_by_id = _cap_by_id(cli_full)
            _open_catalog(page, server)
            page.locator('[data-testid="studio-agents-catalog-surface"]').select_option("webmcp")
            page.wait_for_function(
                "(expected) => (document.querySelector('[data-testid=\"studio-agents-catalog-count\"]')?.textContent || '') === expected",
                arg=f"{cli_webmcp['count']} capacidades", timeout=15000,
            )
            page.wait_for_timeout(500)
            rows = _catalog_rows(page)
            ui_available = {r["id"] for r in rows if "No disponible" not in r["pills"]}
            _select_and_wait_detail(page, "task.next", 404)
            banner = page.locator('[data-testid="studio-agents-catalog-unavailable"]').inner_text()
            api_status, api_doc = _api_get(
                server, "/projects/hod/api/capabilities/describe?id=task.next&surface=webmcp&actor=Ilargia")
            cli_rc, cli_doc = _cli_describe(binary, hod_dir, "task.next", surface="webmcp")
            expected = _expected_detail_fields(
                full_by_id["task.next"], "absent", "not-on-surface", 404)
            enabled_in_detail = page.locator(
                '[data-testid="studio-agents-catalog-detail"] button:not([disabled])').count()
            return {
                "webmcp_count_matches_cli": page.locator(
                    '[data-testid="studio-agents-catalog-count"]').inner_text() == f"{cli_webmcp['count']} capacidades",
                "available_ids_match_cli_webmcp": ui_available == {c["id"] for c in cli_webmcp["capabilities"]},
                "banner_motive_not_on_surface": bool(
                    "not-on-surface" in banner and "HTTP 404" in banner),
                "banner_alternative_lists_surfaces": "CLI" in banner,
                "api_describe_absent": bool(
                    api_status == 404 and api_doc.get("status") == "absent"
                    and api_doc.get("reason") == "not-on-surface"
                    and api_doc.get("capability") is None),
                "cli_describe_absent_agrees": bool(
                    cli_rc == 1 and cli_doc.get("status") == "absent"
                    and cli_doc.get("reason") == "not-on-surface"
                    and cli_doc.get("capability") is None),
                "detail_fields_match_declared_when_absent": _detail_fields(page) == expected,
                "no_enabled_action_in_absent_detail": enabled_in_detail == 0,
            }, {
                "webmcp_count": cli_webmcp["count"],
                "banner": banner[:400],
                "enabled_buttons_in_detail": enabled_in_detail,
            }
        finally:
            page.close()

    record("perfil_solo_lectura_denied", j_perfil_denied)
    record("superficie_webmcp_ausente", j_superficie)

    def j_api_drawer() -> tuple[dict[str, bool], dict[str, Any]]:
        page = new_page()
        try:
            cli_full = _cli_discover(binary, hod_dir)
            page.goto(server.address + "/projects/hod/agents")
            page.wait_for_selector('[data-testid="studio-agents-hero"]', timeout=30000)
            page.locator('[data-testid="studio-agents-api"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-agents-api-panel"]', timeout=10000)
            page.wait_for_timeout(500)
            panel_text = page.locator('[data-testid="studio-agents-api-panel"]').inner_text()
            focus_open = page.evaluate("document.activeElement?.getAttribute('data-testid')")
            caps_status, caps_doc = _api_get(server, "/projects/hod/api/capabilities")
            gaps = ", ".join(g.get("area", "") for g in cli_full.get("uncataloguedGaps", []))
            trap = page.evaluate(
                "() => { const panel = document.querySelector('[data-testid=\"studio-agents-api-panel\"]'); "
                "const f = Array.from(panel.querySelectorAll('a[href], button:not([disabled]), "
                "input:not([disabled]):not([type=\"hidden\"]), select:not([disabled]), "
                "textarea:not([disabled]), [tabindex]')).filter((e) => e.tabIndex >= 0); "
                "return {count: f.length, first: f[0]?.getAttribute('data-testid') || null, "
                "last: f[f.length - 1]?.getAttribute('data-testid') || null}; }"
            )
            if trap.get("last"):
                page.locator(f'[data-testid="{trap["last"]}"]').focus()
            page.keyboard.press("Tab")
            page.wait_for_timeout(200)
            focus_after_tab = page.evaluate("document.activeElement?.getAttribute('data-testid')")
            if trap.get("first"):
                page.locator(f'[data-testid="{trap["first"]}"]').focus()
            page.keyboard.press("Shift+Tab")
            page.wait_for_timeout(200)
            focus_after_shift_tab = page.evaluate("document.activeElement?.getAttribute('data-testid')")
            page.keyboard.press("Escape")
            page.wait_for_timeout(400)
            closed_after_esc = page.locator('[data-testid="studio-agents-api-panel"]').count() == 0
            focus_after_esc = page.evaluate("document.activeElement?.getAttribute('data-testid')")
            page.locator('[data-testid="studio-agents-api"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-agents-api-panel"]', timeout=10000)
            page.locator('[data-testid="studio-agents-api-backdrop"]').click(timeout=10000)
            page.wait_for_timeout(400)
            closed_after_backdrop = page.locator('[data-testid="studio-agents-api-panel"]').count() == 0
            return {
                "served_profile_and_version_in_drawer": bool(
                    "Perfil servido: local" in panel_text
                    and f"Catálogo v{cli_full.get('catalogVersion')}" in panel_text
                    and f"{cli_full.get('count')} capacidades" in panel_text),
                "real_endpoints_shown": bool(
                    "GET /api/capabilities/discover?permission=read&surface=cli" in panel_text
                    and "GET /api/capabilities/describe?id=task.view" in panel_text),
                "limits_documented": bool(
                    "permission must be read or write" in panel_text
                    and "versionStatus unsupported" in panel_text
                    and "403 denegado" in panel_text
                    and "hosted-profile" in panel_text),
                "uncatalogued_gaps_listed": gaps != "" and gaps in panel_text,
                "capabilities_endpoint_agrees": bool(
                    caps_status == 200 and caps_doc.get("servingProfile") == "local"),
                "focus_lands_on_close": focus_open == "studio-agents-api-close",
                "tab_from_last_focusable_wraps_to_first_in_drawer": bool(
                    (trap.get("count") or 0) >= 1 and focus_after_tab == trap.get("first")),
                "shift_tab_from_first_focusable_wraps_to_last_in_drawer": bool(
                    (trap.get("count") or 0) >= 1 and focus_after_shift_tab == trap.get("last")),
                "escape_closes_and_restores_focus": bool(
                    closed_after_esc and focus_after_esc == "studio-agents-api"),
                "backdrop_closes": closed_after_backdrop,
            }, {
                "focus_open": focus_open, "focus_after_esc": focus_after_esc,
                "drawer_focus_trap": trap, "focus_after_tab": focus_after_tab,
                "focus_after_shift_tab": focus_after_shift_tab,
                "gaps": gaps,
                "panel_excerpt": panel_text[:300].replace("\n", " | "),
            }
        finally:
            page.close()

    def j_consola() -> tuple[dict[str, bool], dict[str, Any]]:
        page = new_page()
        try:
            page.goto(server.address + "/projects/hod/agents")
            page.wait_for_selector('[data-testid="studio-agents-hero"]', timeout=30000)
            page.locator('[data-testid="studio-agents-tab-console"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-agents-notice"]', timeout=10000)
            notice = page.locator('[data-testid="studio-agents-notice"]').inner_text()
            return {
                "console_declares_r9_19": "R9-19" in notice,
                "console_does_not_simulate": page.locator('[data-testid="studio-agents-hero"]').count() == 1,
            }, {"notice": notice[:300]}
        finally:
            page.close()

    record("api_local_drawer", j_api_drawer)
    record("consola_declarada_r9_19", j_consola)

    def j_movil() -> tuple[dict[str, bool], dict[str, Any]]:
        mcontext = browser.new_context(viewport={"width": 390, "height": 844}, locale="en-US",
                                       timezone_id="Europe/Madrid", color_scheme="light")
        mcontext.add_init_script(
            "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
            "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
        )
        mcontext.on("pageerror", lambda exc: page_errors.append(str(exc)[:300]))
        page = new_page(mcontext)
        try:
            _open_catalog(page, server)
            overflow = page.evaluate(
                "() => ({doc: document.documentElement.scrollWidth, body: document.body.scrollWidth, "
                "inner: window.innerWidth})"
            )
            page.locator('[data-testid="studio-agents-tab-coordination"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-agents-hero"]', timeout=30000)
            page.locator('[data-testid="studio-agents-api"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-agents-api-panel"]', timeout=10000)
            panel_w = page.evaluate(
                "() => { const r = document.querySelector('[data-testid=\"studio-agents-api-panel\"]').getBoundingClientRect(); return r.width; }"
            )
            return {
                "no_horizontal_overflow_mobile": bool(overflow["doc"] <= 390 and overflow["body"] <= 390),
                "api_panel_fits_mobile": bool(panel_w <= 390),
            }, {"overflow": overflow, "panel_width": panel_w}
        finally:
            page.close()
            mcontext.close()

    def j_clasico() -> tuple[dict[str, bool], dict[str, Any]]:
        ccontext = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
                                       timezone_id="Europe/Madrid", color_scheme="light")
        ccontext.add_init_script(
            "try { localStorage.setItem('hodei.studioNavigation', 'false'); "
            "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
        )
        ccontext.on("pageerror", lambda exc: page_errors.append(str(exc)[:300]))
        page = new_page(ccontext)
        try:
            page.goto(server.address + "/projects/hod/agents")
            page.wait_for_selector('[data-testid="studio-declared-view"]', timeout=30000)
            view = page.locator('[data-testid="studio-declared-view"]').get_attribute("data-view")
            return {
                "classic_declared_view_renders": view == "agents",
                "no_studio_agents_root_classic": page.locator('[data-testid="studio-agents"]').count() == 0,
            }, {"view": view}
        finally:
            page.close()
            ccontext.close()

    record("movil_sin_desborde", j_movil)
    record("clasico_sin_marco", j_clasico)
    context.close()

    tree_after = _tree_snapshot_workspace(workspace_copy)
    changed = _changed_keys(tree_before, tree_after)
    journeys["sin_escritura_en_navegacion"] = {
        "result": "PASS" if changed == [] else "FAIL",
        "checks": {"tree_byte_identical_after_navigation": changed == []},
        "detail": {"changed_keys": changed[:20], "tracked_files_before": len(tree_before)},
    }
    journeys["_page_errors"] = page_errors
    journeys["_tree_changed"] = changed
    return journeys


def api_negatives(server: WsServer, binary: Path, workspace_copy: Path,
                  id_map: dict[str, Any]) -> dict[str, Any]:
    """Independent CLI/API verdicts: denied vs absent vs invalid.

    All reads: the tree snapshot before/after must stay identical.
    """
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    before = _tree_snapshot_workspace(workspace_copy)
    base = "/projects/hod/api/capabilities"
    cli_full = _cli_discover(binary, hod_dir)
    cli_read = _cli_discover(binary, hod_dir, permission="read")
    cli_webmcp = _cli_discover(binary, hod_dir, surface="webmcp")
    st_full, api_full = _api_get(server, f"{base}/discover")
    st_read, api_read = _api_get(server, f"{base}/discover?permission=read")
    st_web, api_web = _api_get(server, f"{base}/discover?surface=webmcp")
    st_bad_perm, _ = _api_get(server, f"{base}/discover?permission=bogus")
    st_bad_surf, _ = _api_get(server, f"{base}/discover?surface=bogus")
    st_bad_ver, _ = _api_get(server, f"{base}/discover?version=abc")
    st_ver99, api_ver99 = _api_get(server, f"{base}/discover?version=99")
    st_no_id, _ = _api_get(server, f"{base}/describe")
    st_avail, api_avail = _api_get(server, f"{base}/describe?id=task.view")
    st_denied, api_denied = _api_get(server, f"{base}/describe?id=task.edit&permission=read")
    st_absent_surf, api_absent_surf = _api_get(server, f"{base}/describe?id=task.next&surface=webmcp")
    st_absent_unknown, api_absent_unknown = _api_get(server, f"{base}/describe?id=task.nope")
    cli_hosted = _cli_discover(binary, hod_dir, hosted=True)
    _, cli_hosted_known = _cli_describe(binary, hod_dir, "task.view", hosted=True)
    _, cli_hosted_unknown = _cli_describe(binary, hod_dir, "task.nope", hosted=True)
    ver_code, ver_out = _run_cli(binary, hod_dir, ["capabilities", "describe", "task.view", "--version", "99", "--json"])
    try:
        cli_ver99 = json.loads(ver_out)
    except Exception:
        cli_ver99 = {}
    after = _tree_snapshot_workspace(workspace_copy)
    changed = _changed_keys(before, after)

    def same_caps(a: dict[str, Any], b: dict[str, Any]) -> bool:
        return a.get("capabilities") == b.get("capabilities") and a.get("count") == b.get("count")

    checks = {
        "api_discover_full_equals_cli": bool(st_full == 200 and same_caps(cli_full, api_full)),
        "api_discover_read_equals_cli": bool(st_read == 200 and same_caps(cli_read, api_read)),
        "api_discover_webmcp_equals_cli": bool(st_web == 200 and same_caps(cli_webmcp, api_web)),
        "api_describe_available_200": bool(
            st_avail == 200 and api_avail.get("status") == "available"
            and api_avail.get("reason") == "ok" and (api_avail.get("capability") or {}).get("id") == "task.view"),
        "api_describe_denied_read_403": bool(
            st_denied == 403 and api_denied.get("status") == "denied"
            and api_denied.get("reason") == "permission-denied"),
        "api_describe_absent_surface_404": bool(
            st_absent_surf == 404 and api_absent_surf.get("status") == "absent"
            and api_absent_surf.get("reason") == "not-on-surface"
            and api_absent_surf.get("capability") is None),
        "api_describe_absent_unknown_404": bool(
            st_absent_unknown == 404 and api_absent_unknown.get("status") == "absent"
            and api_absent_unknown.get("reason") == "unknown-capability"),
        "api_describe_missing_id_400": st_no_id == 400,
        "api_discover_invalid_permission_400": st_bad_perm == 400,
        "api_discover_invalid_surface_400": st_bad_surf == 400,
        "api_discover_invalid_version_400": st_bad_ver == 400,
        "api_discover_unsupported_version_empty": bool(
            st_ver99 == 200 and api_ver99.get("count") == 0
            and api_ver99.get("versionStatus") == "unsupported"
            and api_ver99.get("capabilities") == []),
        "cli_hosted_discover_zero": bool(
            cli_hosted.get("profile") == "hosted" and cli_hosted.get("count") == 0
            and cli_hosted.get("capabilities") == []),
        "cli_hosted_describe_known_denied": bool(
            cli_hosted_known.get("status") == "denied"
            and cli_hosted_known.get("reason") == "hosted-profile"),
        "cli_hosted_describe_unknown_absent": bool(
            cli_hosted_unknown.get("status") == "absent"
            and cli_hosted_unknown.get("reason") == "unknown-capability"),
        "cli_describe_unsupported_version_absent": bool(
            cli_ver99.get("status") == "absent"
            and cli_ver99.get("reason") == "unsupported-version"),
        "negatives_write_nothing": changed == [],
    }
    return {
        "checks": checks,
        "detail": {
            "statuses": {
                "discover_full": st_full, "discover_read": st_read, "discover_webmcp": st_web,
                "bad_permission": st_bad_perm, "bad_surface": st_bad_surf, "bad_version": st_bad_ver,
                "version99": st_ver99, "describe_no_id": st_no_id, "describe_available": st_avail,
                "describe_denied": st_denied, "describe_absent_surface": st_absent_surf,
                "describe_absent_unknown": st_absent_unknown,
            },
            "hosted": {
                "known": [cli_hosted_known.get("status"), cli_hosted_known.get("reason")],
                "unknown": [cli_hosted_unknown.get("status"), cli_hosted_unknown.get("reason")],
            },
            "cli_version99": [cli_ver99.get("status"), cli_ver99.get("reason")],
            "changed_keys": changed[:20],
        },
    }


EXCEPTIONS: list[str] = [
    "Regiones entregadas (AC5): recorte de contenido x=[234,W) escritorio / x=[0,W) movil, y=[0,H) en las seis filas R9-18 (catalogo y api en Visual.csv y Recorridos.csv). El rail (R9-02) queda fuera; el topbar compartido (R9-03) entra en el recorte y su residuo vive en el resto medido. Bordes: PASS en el scope de claves del recibo en las seis filas (0,0 px en escritorio; 1,45 px en catalogo-390, tolerancia 6; fuera de ese scope quedan alcance, nota y caja en catalogo y titulo y pre del panel en api, medidos en slices). Planos: PASS en las seis (delta maximo 0). Numerico: FAIL en las seis (catalogo 1,926 % / 2,327 % / 5,66 %; api 5,67 % / 8,057 % / 16,178 %; excesos sobre el 1 % de 10056 / 9991 / 15340 px en catalogo y ~50720 / 53147 / 49962 px en api, con oscilacion de raster de ±20 px entre corridas en api-1440). Ninguna excepcion convierte el FAIL en PASS; el exceso se descompone en element_slices por caso.",
    "Catalogo, dato de filas (no presentacion): cada fila pinta el titulo servido por el catalogo Rust (title en ingles del activo MCP, p. ej. «Describe Capability») frente al resultado corto en espanol del prototipo («Veredicto y motivo»), y los distintivos salen de los handles servidos (cli/mcp/webmcp) frente a los canales declarados del prototipo (CLI/MCP/WebMCP/SDK/API): 46 de las 52 filas difieren en canales (medido en catalog_dump.justification_vs_52), porque el catalogo Rust no declara handle SDK ni API. El coste vive en los slices fila_1/fila_2/caja (catalogo-1440: 1698 + 2125 + 13132 px; catalogo-1280: 1691 + 2169 + 9707 px; catalogo-390: 2409 + 2791 + 8797 px) mas la nota servida, que anade perfil y permisos (2729/3032 px). Rust conserva la autoridad: ni el titulo ni los distintivos se traducen ni se inventan en el cliente.",
    "Catalogo, controles sin rect de prototipo (presentacion acotada por AC1): el selector de perfil (Local completo / Local solo lectura) no existe en el prototipo; vive en la fila de pestanas solo con la pestana Catalogo abierta (slice perfil = 0 por construccion, coste en alcance/resto) y en movil el texto de alcance se oculta solo en esa pestana (slice alcance 728 px en catalogo-390) porque con el ocupaba una tercera linea y desplazaba la caja 29 px medidos (antes del parche 0131: caja dy 29 y punto plano a 9 RGB sobre el fondo). Las filas moviles van a 12 px para que los titulos servidos conserven una linea (altura de fila del prototipo; edge_max movil 1,45 px).",
    "API local, dato del panel (no presentacion): el drawer pinta los extremos y limites reales servidos por Rust (discover/describe con parametros, 400, version no soportada, veredictos 200/403/404, perfil local, areas sin catalogar) frente a la demostracion window.hodeiStudio del prototipo, que declara en su propio texto estar separada del SDK, el MCP y el WebMCP de produccion. El coste vive en titulo_panel (1744 px en los tres tamanos), codigo_panel (5543 px escritorio, 5936 px movil) y el resto del panel (47655 / 47637 / 45573 px). El fondo atenuado es la coordinacion servida (HOD-101 elegida por task.next) frente a la semilla del prototipo (HOD-105): slices fondo 4169 / 4004 px en escritorio y 0 en movil (drawer a ancho completo).",
    "Suelo del rasterizador del kit sin candidato: el render local del prototipo en este mismo Chromium ya diverge de la referencia del kit sobre el presupuesto del 1 % en catalogo-1280 (1,189 %, 8957 px), catalogo-390 (2,649 %, 8719 px) y api-390 (2,145 %, 7059 px); en catalogo-1440 (0,77 %), api-1440 (0,693 %) y api-1280 (0,949 %) el suelo queda bajo presupuesto. Medido sin candidato en same_rasterizer_kit_vs_local: el suelo sin candidato es 0,770 % en catalogo-1440, 0,693 % en api-1440, 1,189 % en catalogo-1280, 0,949 % en api-1280, 2,649 % en catalogo-390 y 2,145 % en api-390. Descomposicion medida en la revision goldfish (solape suelo con candidato dentro de la region entregada, umbral >32 RGB): 7344 px en catalogo-1440, 5256 px en api-1440, 7530 px en catalogo-1280, 4964 px en api-1280, 6119 px en catalogo-390 (32,8 % de sus 18631 px sobre el umbral) y 4902 px en api-390 (9,2 % de sus 53253 px sobre el umbral). Restan pixeles propios del candidato en todas las filas por encima del presupuesto: 12512 px en catalogo-390 (3,8 veces el presupuesto del 1 % de esa fila) y al menos 48351 px en api-390. Contra el prototipo renderizado localmente, sin la referencia del kit, las seis filas siguen en FAIL (1,504 % en catalogo-1440, 5,638 % en api-1440, 1,838 % en catalogo-1280, 8,029 % en api-1280, 5,291 % en catalogo-390 y 16,151 % en api-390): el suelo solapa solo una fraccion menor del exceso de catalogo-390 y de api-390 y no las explica; el FAIL numerico se mantiene en las seis filas.",
    "Alcance exacto del perfil hospedado: este servidor local fija profile local en discover/describe (handler capability_request), asi que la UI nunca pide el perfil hospedado; su veredicto (discover 0, describe denegado hosted-profile para conocidas y ausente unknown-capability para desconocidas) se ejercita por CLI en negatives_api sobre el mismo binario, y el drawer lo declara como limite. Sin recorrido de navegador hospedado (ver NOT_RUN).",
    "Consola JSON declarada, no simulada: la tercera pestana de Agentes declara R9-19 con aviso al abrirla (recorrido consola_declarada_r9_19); el catalogo de R9-18 es descriptivo y ningun detalle ofrece ejecucion (cero botones de accion habilitados en los tres contextos ejercitados: disponible, denegado y ausente).",
]

NOT_RUN = [
    {
        "item": "Lector de pantalla real",
        "cause": "Sin lector de pantalla en el arnes; roles, aria-label, aria-pressed y foco DOM si se ejercitan (foco al abrir el drawer en studio-agents-api-close, trampa Tab/Shift+Tab dentro del drawer y restaura al boton API local al cerrar con Escape, asertado).",
    },
    {
        "item": "Pintura del anillo de foco en pixeles",
        "cause": "El foco se aserta por DOM; el anillo :focus-visible no se aserta en pixeles en ninguna region.",
    },
    {
        "item": "Recorrido de navegador en perfil hospedado",
        "cause": "El servidor local siempre responde profile local; el perfil hospedado se ejercita por CLI (discover 0, describe denegado hosted-profile y ausente unknown-capability) en negatives_api, no por navegador.",
    },
    {
        "item": "Ejecucion de operaciones desde la consola JSON",
        "cause": "Alcance R9-19 (HDB-328): la pestana Consola JSON queda declarada con aviso; el catalogo es descriptivo y no ofrece ejecucion.",
    },
    {
        "item": "Modo de un solo proyecto sin workspace",
        "cause": "Misma pagina; la evidencia es sobre la copia workspace de laboratorio.",
    },
    {
        "item": "Correccion independiente del cotejo",
        "cause": "Esta es la primera evidencia de R9-18.",
    },
]

RISKS = [
    "El catalogo visible deriva disponibilidad del contexto presentado (perfil completo o solo lectura, superficie): discover local nunca pide otro perfil que no sea local, asi que el veredicto hospedado solo puede verse por CLI; la UI lo declara en el drawer de API local.",
    "Las filas no disponibles se conservan visibles con motivo y alternativa en vez de ocultarse: buscar por una operacion de escritura en solo lectura la encuentra denegada, nunca activa; el conteo visible del cuerpo es siempre el de disponibles del contexto; la pestana muestra en cambio el total declarado sin filtrar (52 tambien en solo lectura, donde los disponibles son 22) y su nombre accesible y titulo declaran ambos numeros («N declaradas en total, M disponibles en este perfil») para que el total no se lea como conteo unico.",
    "Los distintivos de fila salen de los handles servidos (cli/mcp/webmcp): operaciones historicamente anunciadas con SDK/API en el prototipo aparecen sin esos distintivos porque el catalogo Rust no declara ese handle; no se inventa ninguno.",
]


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-327" not in line]
	return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB327 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB327 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB327 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb327-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-327",
		"alcance": "R9-18 catalogo visible y API local (pagina Agentes Studio: pestana Catalogo servida por discover y describe de capabilities.rs - pestanas de agentes, selector de perfil, buscador, operacion seleccionada con campos obligatorios, version, efecto y disponibilidad por perfil/superficie - y drawer de API local con endpoints y limites reales) sin tienda paralela ni ejecucion (la consola JSON es R9-19)",
		"metodo": {
			"regions": "catalogo/api crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded)",
			"bands": "catalogo: cabecera/buscador_y_nota/lista; api: panel_cabecera/panel_codigo/panel_resto, cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is CATALOGO_EDGE_KEYS / API_EDGE_KEYS only",
			"flats": "median RGB patches within +/-5 per channel at landmark-derived points",
			"journeys": "real mouse travel in Playwright over the workspace lab copy: coordination tab, catalog tab with served count (tab, count text, row ids in order, titles and handle pills contrasted against CLI discover), search filtering and restore, selected-operation detail contrasted field by field against API describe and CLI describe (required inputs, properties, conditional properties, permission, effects, version, idempotency, offline, handles, cliHelp, availability), read-only profile negative (write operation shows the real 403 permission-denied motive and alternative with no enabled action button, contrasted by API and CLI describe), WebMCP surface negative (task.next absent not-on-surface 404 with alternative surfaces, no enabled action), API local drawer (served profile/version/count, real endpoints and limits, focus to close asserted in DOM, Tab/Shift+Tab trapped inside the drawer (wrap last-to-first and first-to-last), Escape closes and restores focus, backdrop closes), declared JSON console notice (R9-19), mobile no-overflow, classic frame renders the declared view; the whole navigation leaves the tree byte-identical",
		},
	}
	user_backlog_before = tree_fingerprint(REPO_ROOT / "backlog")
	repo_status_before = _repo_status_excluding_evidence()
	journeys: dict[str, Any] = {}
	negatives_api: dict[str, Any] = {}
	catalog_data: dict[str, Any] = {}
	run1_cases: list[dict[str, Any]] = []
	run2_cases: list[dict[str, Any]] = []
	cli_run1: dict[str, Any] = {}
	cli_run2: dict[str, Any] = {}
	try:
		visual_rows, manifest = load_visual(kit_root)
		kit_check = verify_references(kit_root, manifest)
		manifest_doc = {
			"visual_rows": len(visual_rows),
			"unique_references": len(manifest),
			"r9_18_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-18"),
			"sha256sums_entries": kit_check["sha256sums_entries"],
			"entries": [
				{
					"reference": e["reference"],
					"sha256": e["sha256_expected"],
					"row_count": e["row_count"],
					"cases": sorted(set(e["cases"])),
					"sizes": sorted(set(e["sizes"])),
				}
				for e in manifest
			],
		}
		manifest_path = out_dir / "reference-manifest.json"
		manifest_path.write_text(json.dumps(manifest_doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
		receipt["kit"] = {
			"unique_references": len(manifest),
			"visual_rows": len(visual_rows),
			"checked": kit_check["checked"],
			"missing": kit_check["missing"],
			"altered": kit_check["altered"],
			"total_reference_bytes": kit_check["total_bytes"],
			"reference_manifest_sha256": sha256_file(manifest_path),
		}
		if kit_check["missing"] or kit_check["altered"] or kit_check["checked"] != len(manifest):
			integrity_failures.append("reference verification failed")
		receipt["binario"] = binary_fingerprint(Path(binary))
		receipt["bundle"] = bundle_fingerprint()
		seed_data = json.loads(
			(kit_root / "referencia" / "pantallas" / "semilla.json").read_text(encoding="utf-8")
		)
		master = work_root / "master-seed"
		master.mkdir(parents=True, exist_ok=True)
		id_map = build_seed(Path(binary), kit_root, master)
		(master / "id-map.json").write_text(
			json.dumps(id_map, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
		)
		ws_lines = ["projects:"]
		for prefix in ("HOD", "PK", "ND"):
			ws_lines.append(f"  {prefix.lower()}: {{path: {id_map['projects'][prefix]['dir']}}}")
		(master / "backlog-workspace.yml").write_text("\n".join(ws_lines) + "\n", encoding="utf-8")
		expected_counts = {"Pendiente": 4, "En curso": 3, "Terminada": 3}
		counts_ok = id_map["board_counts_hod"] == expected_counts
		if not counts_ok:
			integrity_failures.append(f"HOD board counts {id_map['board_counts_hod']} != 4/3/3")
		receipt["seed"] = {
			"projects": id_map["projects"],
			"board_counts_hod": id_map["board_counts_hod"],
			"board_counts_ok": counts_ok,
		}
		runs_dir = work_root / "runs"
		with sync_playwright() as playwright:
			browser = playwright.chromium.launch(args=["--disable-gpu", "--disable-lcd-text"])
			proto = render_prototype(browser, kit_root, work_root)
			copy1 = work_root / "run1-seed"
			shutil.copytree(master, copy1)
			server1 = WsServer(Path(binary), copy1, work_root / "run1-server.log", "/api/workspace")
			if not server1.ready():
				integrity_failures.append("run1 server did not become ready")
			else:
				cli_run1 = compare_cli_to_seed(id_map["tasks"], Path(binary), copy1, seed_data)
				if cli_run1["mismatches"]:
					integrity_failures.append(f"run1 CLI/seed mismatches: {cli_run1['mismatches'][:4]}")
				run1_cases = capture_cases(browser, server1, kit_root, proto, runs_dir, "run1")
				catalog_data = catalog_dump(
					server1, Path(binary), master, id_map,
					proto.get("prototype_catalog"), kit_root)
				journeys = run_journeys(browser, server1, Path(binary), copy1, id_map)
				negatives_api = api_negatives(server1, Path(binary), copy1, id_map)
			server1.stop()
			copy2 = work_root / "run2-seed"
			shutil.copytree(master, copy2)
			server2 = WsServer(Path(binary), copy2, work_root / "run2-server.log", "/api/workspace")
			if not server2.ready():
				integrity_failures.append("run2 server did not become ready")
			else:
				cli_run2 = compare_cli_to_seed(id_map["tasks"], Path(binary), copy2, seed_data)
				if cli_run2["mismatches"]:
					integrity_failures.append(f"run2 CLI/seed mismatches: {cli_run2['mismatches'][:4]}")
				run2_cases = capture_cases(browser, server2, kit_root, proto, runs_dir, "run2")
			server2.stop()
			browser.close()
			for case in run2_cases:
				src = Path(case["candidate"])
				if src.is_file():
					shutil.copy2(src, out_dir / src.name)
		receipt["visual"] = {
			"landmarks_prototype": proto["landmarks"],
			"same_rasterizer_kit_vs_local": proto["same_rasterizer"],
			"font_isolation": {
				"prototype_inter": inter_woff2_fingerprint(
					(kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html").read_text(encoding="utf-8", errors="replace")),
				"served_inter": served_inter_fingerprint(),
			},
			"run1": run1_cases,
			"run2": run2_cases,
		}
		determinism = []
		by_key1 = {(c["state"], c["width"]): c for c in run1_cases}
		for case in run2_cases:
			other = by_key1.get((case["state"], case["width"]))
			if other is None:
				determinism.append({"case": f'{case["state"]}-{case["width"]}', "ok": False, "detail": "missing in run1"})
				continue
			pct_delta = abs((case.get("pct_over_threshold") or 0) - (other.get("pct_over_threshold") or 0))
			determinism.append({
				"case": f'{case["state"]}-{case["width"]}',
				"ok": bool(case["verdict"] == other["verdict"] and pct_delta <= 0.05),
				"verdict_run1": other["verdict"], "verdict_run2": case["verdict"],
				"pct_delta": round(pct_delta, 3),
			})
		if not all(d["ok"] for d in determinism) or len(determinism) != 6:
			integrity_failures.append(f"run1/run2 determinism diverged: {determinism}")
		receipt["visual"]["determinism"] = determinism
		receipt["visual"]["element_slices_run1"] = {
			f'{case["state"]}-{case["width"]}': case.get("element_slices")
			for case in run1_cases
		}
		receipt["journeys"] = journeys
		receipt["catalog_dump"] = catalog_data
		receipt["negatives_api"] = negatives_api
		receipt["seed_cli"] = {"run1": {k: cli_run1.get(k) for k in ("checked", "mismatches") if k in cli_run1},
		                       "run2": {k: cli_run2.get(k) for k in ("checked", "mismatches") if k in cli_run2}}
		journey_failures = [name for name, entry in journeys.items()
		                    if not name.startswith("_") and entry.get("result") != "PASS"]
		if journey_failures:
			integrity_failures.append(f"journey failures: {journey_failures}")
		if journeys.get("_page_errors"):
			integrity_failures.append(f"page errors during journeys: {journeys['_page_errors']}")
		neg_checks = (negatives_api or {}).get("checks") or {}
		if not neg_checks or not all(neg_checks.values()):
			integrity_failures.append(f"api negatives checks failed: {neg_checks}")
		dump_checks = {k: catalog_data.get(k) for k in (
			"cli_api_full_equal", "cli_api_read_equal", "cli_api_webmcp_equal")}
		if catalog_data and not all(dump_checks.values()):
			integrity_failures.append(f"catalog CLI/API disagreement: {dump_checks}")
		receipt["exceptions"] = EXCEPTIONS
		receipt["not_run"] = NOT_RUN
		receipt["risks"] = RISKS
		product_pass = bool(
			counts_ok
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run1_cases)
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2_cases)
			and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
			and not journey_failures
		)
		receipt["verdict"] = "PASS" if product_pass else "FAIL"
		receipt["verdict_detail"] = (
			"catalogo/api regions within R9-18 tolerances and journeys pass"
			if product_pass else
			"catalogo/api region diverges from Studio or a journey failed; see visual cases, journeys, catalog_dump and exceptions (excess decomposed in element_slices)")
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
	isolation_ok = (
		user_backlog_before == user_backlog_after
		and repo_status_before == _repo_status_excluding_evidence()
		and (args.keep_workdir or not work_root.exists())
	)
	receipt.setdefault("seguridad_regresion", {})
	receipt["seguridad_regresion"]["isolation"] = {
		"seed_only_in_temp_workdir": True,
		"workdir_removed": not work_root.exists(),
		"user_backlog_unchanged": user_backlog_before == user_backlog_after,
		"repo_status_excluding_evidence_unchanged": repo_status_before == _repo_status_excluding_evidence(),
		"repo_status_before_excluding_evidence": repo_status_before[:2000],
		"repo_status_after_excluding_evidence": _repo_status_excluding_evidence()[:2000],
		"ok": isolation_ok,
	}
	if not isolation_ok:
		integrity_failures.append("isolation breach: user project or worktree changed outside evidence")
	receipt["harness_integrity"] = {
		"status": "PASS" if not integrity_failures else "FAIL",
		"failures": integrity_failures,
	}
	receipt["receipt_sha256"] = receipt_digest(receipt)
	receipt_path = out_dir / "receipt.json"
	receipt_path.write_text(json.dumps(receipt, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
	for case in receipt.get("visual", {}).get("run1", []):
		print(f"HDB327 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB327 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB327 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB327 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB327-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-327", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb327-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/estados/catalogo-1440.png"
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
		bad = verify_references(root, manifest)
		expect("substituted-reference-detected", len(bad["altered"]) == 1, str(bad["altered"][:1]))
	try:
		from PIL import Image
		import numpy as np

		with tempfile.TemporaryDirectory(prefix="hdb327-region-") as tmp:
			base = np.full((200, 400, 3), (255, 255, 255), dtype=np.uint8)
			base[20:40, 20:200] = (23, 34, 57)
			ref_p = Path(tmp) / "ref.png"
			same_p = Path(tmp) / "same.png"
			shifted = base.copy()
			shifted[30:50, 20:200] = (23, 34, 57)
			shifted[20:30, 20:200] = (255, 255, 255)
			shifted_p = Path(tmp) / "shifted.png"
			Image.fromarray(base).save(ref_p)
			Image.fromarray(base).save(same_p)
			Image.fromarray(shifted).save(shifted_p)
			ok_same = region_compare327(ref_p, same_p, (0, 0, 400, 200), "catalogo")
			ok_shift = region_compare327(ref_p, shifted_p, (0, 0, 400, 200), "catalogo")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			empty_land = {"title": {"x": 20, "y": 20, "w": 40, "h": 20}}
			proto_land = dict(empty_land)
			cand_land = dict(empty_land)
			ok_sliced = region_compare327(ref_p, sliced_p, (0, 0, 400, 200), "catalogo", None, proto_land, cand_land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-title", groups.get("titulo", {}).get("pixels_over") == 800, str(groups.get("titulo", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB327-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB327-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB327-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB327-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB327-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB327-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB327-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-18 catalog and local-API harness and receipt (HDB-327).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB327_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-327")
	parser.add_argument("--workdir", type=Path, default=None, help="Throwaway seed workdir (default: mkdtemp)")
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
