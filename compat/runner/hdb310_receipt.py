#!/usr/bin/env python3
"""R9-03 topbar and search harness and receipt (HDB-310).

Extends the R9-07 harness (``hdb314_receipt.py``), which extends R9-04
(``hdb311_receipt.py``), R9-02 (``hdb309_receipt.py``) and R9-01
(``hdb308_receipt.py``): the same kit reference verification, seed
builder and isolation discipline, plus the delivered topbar/panel
region comparison (scope breadcrumb, search button, history, theme and
settings; Ctrl+K side panel with grouped suggestions), the homonym
search journey with CLI readback (MCP asserted only for the ND homonym title), the late-response and
undo/redo negatives, and theme/settings/suggestion travel.

Exit-code contract (no false successes), mirroring HDB-314:

- ``0`` — harness integrity holds (references verify, seed/CLI agrees,
  both capture runs agree, journeys executed, negatives detected). The
  product verdict lives in the receipt; ``--strict-product`` also exits
  ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):

- ``board``: the topbar band itself — desktop
  ``x=[rail,W)``, ``y=[0,topbar bottom)``; mobile ``x=[0,W)`` with the
  wrapped two-row bar. The exact box is cut from the prototype topbar
  rect measured locally in this same Chromium.
- ``buscar``: the side search panel itself — desktop
  ``x=[W-540,W)``, ``y=[0,H)``; mobile the full viewport. The dimmed
  board and topbar under the backdrop belong to the board state and are
  not compared here (the backdrop color itself follows the prototype).

Modes: full run (default), ``--verify`` and offline ``--self-test``.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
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
	cli_task_view,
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
from hdb308_seed import build_seed, created_id, run_cli  # noqa: E402
from hdb309_receipt import WsServer, inter_woff2_fingerprint, served_inter_fingerprint, style_probe  # noqa: E402
from hdb311_receipt import _pixel_box, _rect_delta, flat_compare  # noqa: E402
from hdb314_receipt import McpClient  # noqa: E402

STATES = ["board", "buscar"]
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
PANEL_WIDTH = 540
HOMONYM_TITLE = "Tarea homonima R9-03"
HOMONYM_TOKEN = "homonima R9-03"


def _round_rect_right(rect: dict[str, Any]) -> int:
	return int(round(float(rect["x"]) + float(rect["w"])))


def region_box(state: str, width: int, height: int,
               proto: dict[str, Any]) -> tuple[int, int, int, int]:
	"""Delivered region (x0, y0, x1, y1) cut from measured prototype rects."""
	if state == "board":
		topbar = proto.get("topbar") or {}
		x0 = int(round(float(topbar.get("x", 234 if width > 390 else 0))))
		y1 = int(round(float(topbar.get("y", 0)) + float(topbar.get("h", 60))))
		return (x0, 0, width, y1)
	panel = proto.get("panel") or {}
	x0 = int(round(float(panel.get("x", width - PANEL_WIDTH))))
	return (x0, 0, width, height)


def edge_tolerance(width: int) -> float:
	return 6.0 if width <= 390 else 4.0


def _band_int(landmarks: dict[str, Any], key: str, fallback: int) -> int:
	rect = landmarks.get(key) or {}
	return int(round(float(rect["y"]))) if rect else fallback


def _rect_bottom(landmarks: dict[str, Any], key: str, fallback: int) -> int:
	rect = landmarks.get(key) or {}
	return int(round(float(rect["y"]) + float(rect["h"]))) if rect else fallback


def bands_from_landmarks(state: str, landmarks: dict[str, Any],
                         height: int) -> list[tuple[str, int, int]]:
	"""Diagnostic band rows cut at measured prototype landmark edges."""
	if state == "board":
		topbar_bottom = _rect_bottom(landmarks, "topbar", 60)
		menu = landmarks.get("menu")
		if menu:
			row1_bottom = int(round(float(menu["y"]) + float(menu["h"])))
			return [("fila-menu", 0, row1_bottom), ("fila-acciones", row1_bottom, topbar_bottom)]
		return [("barra", 0, topbar_bottom)]
	head_bottom = _rect_bottom(landmarks, "head", 68)
	input_bottom = _rect_bottom(landmarks, "input", head_bottom + 60)
	hits = landmarks.get("hits") or []
	suggest_top = int(round(float(hits[0]["y"]))) if hits else input_bottom + 30
	return [
		("cabecera", 0, head_bottom),
		("campo", head_bottom, suggest_top),
		("sugerencias", suggest_top, height),
	]


def flat_points(state: str, landmarks: dict[str, Any], width: int,
                height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	topbar = landmarks.get("topbar")
	if topbar and state == "board":
		points["topbar_paper"] = (float(topbar["x"]) + float(topbar["w"]) / 2.0,
		                          float(topbar["y"]) + 4.0)
	pill = landmarks.get("pill")
	if pill:
		points["pill_tint"] = (float(pill["x"]) + 3.0, float(pill["y"]) + float(pill["h"]) / 2.0)
	search = landmarks.get("search")
	if search:
		points["search_paper"] = (float(search["x"]) + float(search["w"]) - 5.0,
		                          float(search["y"]) + float(search["h"]) / 2.0)
	panel = landmarks.get("panel")
	head = landmarks.get("head")
	if panel and head and state == "buscar":
		points["panel_paper"] = (float(head["x"]) + float(head["w"]) - 120.0,
		                         float(head["y"]) + 6.0)
	hit = (landmarks.get("hits") or [None])[0]
	if hit:
		points["hit_paper"] = (float(hit["x"]) + float(hit["w"]) - 6.0,
		                       float(hit["y"]) + float(hit["h"]) / 2.0)
	return {
		name: (cx, cy)
		for name, (cx, cy) in points.items()
		if 2.0 <= cx <= width - 3.0 and 2.0 <= cy <= height - 3.0
	}


def _one(source: dict[str, Any], key: str) -> list[Any]:
	rect = source.get(key)
	return [rect] if rect else []


def _slice_groups(state: str, proto: dict[str, Any],
                  cand: dict[str, Any]) -> list[tuple[str, list[Any], list[Any]]]:
	"""Ordered (name, prototype rects, candidate rects) slice groups."""
	if state == "board":
		groups = [
			("miga", _one(proto, "pill") + _one(proto, "scope"),
			 _one(cand, "pill") + _one(cand, "scope")),
			("menu", _one(proto, "menu"), _one(cand, "menu")),
			("buscar", _one(proto, "search"), _one(cand, "search")),
			("historial", _one(proto, "undo") + _one(proto, "redo") + _one(proto, "sep"),
			 _one(cand, "undo") + _one(cand, "redo") + _one(cand, "sep")),
			("tema", _one(proto, "theme"), _one(cand, "theme")),
			("ajustes", _one(proto, "settings"), _one(cand, "settings")),
		]
	else:
		groups = [
			("cabecera", _one(proto, "head") + _one(proto, "title") + _one(proto, "close"),
			 _one(cand, "head") + _one(cand, "title") + _one(cand, "close")),
			("campo", _one(proto, "input") + _one(proto, "rule"),
			 _one(cand, "input") + _one(cand, "rule")),
			("sugerencias", list(proto.get("hits") or []), list(cand.get("hits") or [])),
		]
	return [(name, [r for r in rects if r], [r for r in cand_rects if r])
	        for name, rects, cand_rects in groups]


def element_slice_counts(diff: Any, box: tuple[int, int, int, int],
                         proto: dict[str, Any], cand: dict[str, Any],
                         state: str) -> dict[str, Any]:
	"""Masked pixel attribution over prototype element rects, in order.

	Each pixel over the threshold is attributed to the first slice group
	whose rounded prototype rects (clipped to the delivered region)
	contain it, so the groups plus the remainder reconcile exactly with
	the region total even where rects overlap.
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
			"rects clipped to the delivered region, attributed in order "
			"(" + "/".join(name for name, _, _ in _slice_groups(state, proto, cand)) +
			") with a claimed mask"),
		"groups": out,
		"sum_pixels_over": total,
		"region_pixels_over": region_total,
		"remainder_pixels_over": region_total - total,
		"remainder_note": (
			"El resto no atribuido a rects del prototipo es inferencia causal "
			"(mismos elementos en huecos entre rects), no medicion del slicer; "
			"el slicer solo mide los grupos."),
	}


def region_compare310(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str, bands: list[tuple[str, int, int]] | None = None,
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
		slices = element_slice_counts(diff, box, proto_landmarks, cand_landmarks, state)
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


PROTO_BOARD_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const bar = document.querySelector('#topbar');
  const btnByTitle = (t) => bar ? Array.from(bar.querySelectorAll('button')).find(b => b.title === t) : null;
  const visible = (el) => { if (!el) return null; const cs = getComputedStyle(el); return cs.display !== 'none' && cs.visibility !== 'hidden' ? el : null; };
  return {
    topbar: rect(bar),
    pill: rect(visible(bar?.querySelector('.pill'))),
    scope: rect(visible(bar?.querySelector('.row.desktop'))),
    menu: rect(visible(Array.from(bar?.querySelectorAll('button') || []).find(b => (b.textContent || '').trim().startsWith('Menú')))),
    search: rect(Array.from(bar?.querySelectorAll('button') || []).find(b => (b.textContent || '').includes('Buscar'))),
    sep: rect(visible(bar?.querySelector('.sep'))),
    undo: rect(btnByTitle('Deshacer')),
    redo: rect(btnByTitle('Rehacer')),
    theme: rect(btnByTitle('Cambiar tema')),
    settings: rect(btnByTitle('Configurar')),
  };
}
"""

PROTO_BUSCAR_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const panel = document.querySelector('#panel');
  const close = panel ? Array.from(panel.querySelectorAll('button')).find(b => (b.textContent || '').includes('Cerrar')) : null;
  return {
    panel: rect(panel),
    head: rect(document.querySelector('#modalhead')),
    title: rect(document.querySelector('#modalTitle')),
    close: rect(close),
    input: rect(document.querySelector('#find')),
    rule: rect(document.querySelector('#modalbody hr')),
    hits: Array.from(document.querySelectorAll('#hits .hit')).map(r => rect(r)),
  };
}
"""

CAND_BOARD_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const visible = (el) => { if (!el) return null; const cs = getComputedStyle(el); return cs.display !== 'none' && cs.visibility !== 'hidden' ? el : null; };
  return {
    topbar: rect(byId('studio-topbar')),
    pill: rect(document.querySelector('.studio-topbar-pill')),
    scope: rect(visible(document.querySelector('.studio-topbar-scope'))),
    menu: rect(byId('studio-menu-open')),
    search: rect(byId('studio-search-open')),
    sep: rect(visible(document.querySelector('.studio-topbar-sep'))),
    undo: rect(byId('studio-history-undo')),
    redo: rect(byId('studio-history-redo')),
    theme: rect(byId('studio-theme-toggle')),
    settings: rect(byId('studio-settings-open')),
  };
}
"""

CAND_BUSCAR_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const panel = byId('global-search-dialog');
  return {
    panel: rect(panel),
    head: rect(panel ? panel.querySelector(':scope > div:first-child') : null),
    title: rect(panel ? panel.querySelector('h2') : null),
    close: rect(panel ? Array.from(panel.querySelectorAll('button')).find(b => b.getAttribute('aria-label') === 'Cerrar') : null),
    input: rect(byId('global-search-input')),
    rule: rect(document.querySelector('.studio-search-rule')),
    hits: Array.from(document.querySelectorAll('.studio-search-hit')).map(r => rect(r)),
  };
}
"""

CANDIDATE_STYLE_SELECTORS = {
	"search_button": '[data-testid="studio-search-open"]',
	"pill": ".studio-topbar-pill",
	"scope": ".studio-topbar-scope",
	"topbar": '[data-testid="studio-topbar"]',
}

PROTOTYPE_STYLE_SELECTORS = {
	"search_button": "#topbar .push button:first-of-type",
	"pill": "#topbar .pill",
	"scope": "#topbar .row.desktop",
	"topbar": "#topbar",
}


def edge_compare310(state: str, proto: dict[str, Any], cand: dict[str, Any],
                    width: int) -> dict[str, Any]:
	tol = edge_tolerance(width)
	keys = ("topbar", "pill", "scope", "menu", "search", "sep", "undo", "redo",
	        "theme", "settings") if state == "board" else ("panel", "head", "title", "close", "input", "rule")
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	if state == "buscar":
		for label, plist, clist in (("hits", proto.get("hits") or [], cand.get("hits") or []),):
			for i in range(max(len(plist), len(clist))):
				p = plist[i] if i < len(plist) else None
				c = clist[i] if i < len(clist) else None
				d = _rect_delta(p, c)
				deltas[f"{label}_{i}"] = d
				if d["max"] is not None:
					max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2),
	        "pass": bool(max_delta <= tol), "deltas": deltas}


def _open_prototype_buscar(page: Any) -> None:
	button = page.locator("#topbar button", has_text="Buscar").first
	button.click(timeout=10000)
	page.wait_for_selector("#find", timeout=10000)
	page.wait_for_timeout(700)


def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
	"""Render the kit prototype topbar/panel: landmarks, styles, raster check."""
	html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
	outdir = workdir / "proto-local"
	outdir.mkdir(parents=True, exist_ok=True)
	landmarks: dict[str, Any] = {}
	screenshots: dict[str, Path] = {}
	styles: dict[str, Any] = {}
	for width, height in VIEWPORTS:
		page = browser.new_page(viewport={"width": width, "height": height}, locale="en-US",
		                        timezone_id="Europe/Madrid", color_scheme="light")
		try:
			page.clock.set_fixed_time(FIXED_TIME_UTC)
		except Exception:
			pass
		page.goto(html.as_uri())
		page.wait_for_selector(".taskcard", timeout=30000)
		page.wait_for_timeout(800)
		page.evaluate("document.fonts.ready")
		landmarks[f"board-{width}"] = page.evaluate(PROTO_BOARD_JS)
		if width == 1440:
			styles = style_probe(page, PROTOTYPE_STYLE_SELECTORS)
		shot = outdir / f"board-{width}.png"
		page.screenshot(path=str(shot), animations="disabled")
		screenshots[f"board-{width}"] = shot
		_open_prototype_buscar(page)
		page.evaluate("document.fonts.ready")
		landmarks[f"buscar-{width}"] = page.evaluate(PROTO_BUSCAR_JS)
		shot2 = outdir / f"buscar-{width}.png"
		page.screenshot(path=str(shot2), animations="disabled")
		screenshots[f"buscar-{width}"] = shot2
		page.close()
	same_rasterizer: dict[str, Any] = {}
	for key, shot in screenshots.items():
		state, width_s = key.rsplit("-", 1)
		width = int(width_s)
		height = 900 if width == 1440 else 720 if width == 1280 else 844
		box = region_box(state, width, height, landmarks[key])
		reference = kit_root / "referencia" / "pantallas" / f"{key}.png"
		cmp_result = region_compare310(reference, shot, box, state)
		same_rasterizer[key] = {
			"pct_over_threshold": cmp_result.get("pct_over_threshold"),
			"pixels_over": cmp_result.get("pixels_over"),
			"region_pixels": cmp_result.get("region_pixels"),
			"region_box": list(box),
		}
	return {"landmarks": landmarks, "screenshots": screenshots,
	        "styles_board_1440": styles, "same_rasterizer": same_rasterizer}


def _control_inventory(proto: dict[str, Any], cand: dict[str, Any],
                       box: tuple[int, int, int, int]) -> dict[str, Any]:
	"""Measured absent/outside-region inventory per case.

	Absent = prototype rect present while the candidate landmark is null.
	Outside-region = candidate rect crossing the delivered region box
	(scrollable hit rows below the fold land here; they are not clipped
	controls, they are simply not in the captured viewport).
	"""
	absent: list[str] = []
	for key, proto_val in proto.items():
		if proto_val is None:
			continue
		cand_val = cand.get(key)
		if isinstance(proto_val, list):
			if not isinstance(cand_val, list) or any(c is None for c in cand_val) or len(cand_val) != len(proto_val):
				absent.append(key)
		elif cand_val is None:
			absent.append(key)
	interactive_absent = [
		key for key in absent
		if key in ("search", "undo", "redo", "theme", "settings", "menu", "close", "input")
	]
	outside: list[str] = []
	for key, cand_val in cand.items():
		rects = cand_val if isinstance(cand_val, list) else ([cand_val] if cand_val else [])
		for rect in rects:
			if rect and (rect["x"] < box[0] or rect["y"] < box[1]
			             or rect["x"] + rect["w"] > box[2] or rect["y"] + rect["h"] > box[3]):
				outside.append(key)
				break
	return {
		"absent_candidate_vs_prototype": absent,
		"absent_interactive_controls": interactive_absent,
		"candidate_rects_outside_region": outside,
		"prototype_hits_count": len(proto.get("hits") or []),
		"candidate_hits_count": len(cand.get("hits") or []),
	}


def _open_candidate_buscar(page: Any) -> None:
	page.keyboard.press("Control+k")
	page.wait_for_selector('.studio-search-panel', timeout=15000)
	page.wait_for_selector(".studio-search-hit", timeout=15000)
	page.wait_for_timeout(700)


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
	"""Capture the six Visual.csv R9-03 cases (board/buscar x 3 sizes)."""
	cases: list[dict[str, Any]] = []
	outdir = runs_dir / run_label
	outdir.mkdir(parents=True, exist_ok=True)
	for width, height in VIEWPORTS:
		context = browser.new_context(viewport={"width": width, "height": height}, locale="en-US",
		                              timezone_id="Europe/Madrid", color_scheme="light")
		context.add_init_script(
			"try { localStorage.setItem('hodei.studioNavigation', 'on'); } catch (e) {}"
		)
		for state in STATES:
			page = context.new_page()
			try:
				page.clock.set_fixed_time(FIXED_TIME_UTC)
			except Exception:
				pass
			page.goto(server.address + "/projects/hod/board")
			page.wait_for_selector('[data-testid="studio-topbar"]', timeout=30000)
			page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
			page.wait_for_timeout(1100)
			if state == "buscar":
				_open_candidate_buscar(page)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			cand_landmarks = page.evaluate(CAND_BOARD_JS if state == "board" else CAND_BUSCAR_JS)
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(state, proto_landmarks, height)
			reference = kit_root / "referencia" / "pantallas" / f"{state}-{width}.png"
			box = region_box(state, width, height, proto_landmarks)
			pixels = region_compare310(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
			edges = edge_compare310(state, proto_landmarks, cand_landmarks, width)
			flats = flat_compare(reference, shot, flat_points(state, proto_landmarks, width, height))
			verdict = ("REQUIERE_REVISION"
			           if pixels.get("verdict") == "REQUIERE_REVISION" and edges["pass"] and flats["pass"]
			           else "DIFERENCIA")
			cases.append({
				"state": state, "width": width, "height": height,
				"reference": f"referencia/pantallas/{state}-{width}.png",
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
				"control_inventory": _control_inventory(proto_landmarks, cand_landmarks, box),
			})
			page.close()
		context.close()
	return cases


def create_homonyms(binary: Path, work_root: Path, id_map: dict[str, Any]) -> dict[str, Any]:
	"""Create the homonymous pair by CLI in the run1 HOD and ND stores (AC2)."""
	out: dict[str, Any] = {}
	for prefix in ("HOD", "ND"):
		project_dir = work_root / "run1-seed" / id_map["projects"][prefix]["dir"]
		code, cli_out = run_cli(binary, project_dir, ["task", "create", HOMONYM_TITLE])
		record: dict[str, Any] = {"cli_exit": code, "cli_output": cli_out.strip()[:300]}
		assert code == 0, f"homonym create in {prefix} failed: {cli_out[:300]}"
		task_id = created_id(cli_out)
		assert task_id, f"no created id in CLI output for {prefix}: {cli_out[:300]}"
		record["task_id"] = task_id
		record["cli_title"] = cli_task_view(binary, project_dir, record["task_id"]).get("title")
		assert record["cli_title"] == HOMONYM_TITLE, record
		out[prefix] = record
	return out


def _active_identity(page: Any) -> dict[str, Any]:
	return page.evaluate("""() => {
	  const el = document.activeElement;
	  if (!el) return {tag: null};
	  return {
	    tag: el.tagName,
	    testid: el.getAttribute('data-testid') || null,
	    className: typeof el.className === 'string' ? el.className.slice(0, 80) : null,
	    text: (el.textContent || '').trim().replace(/\\s+/g, ' ').slice(0, 80),
	  };
	}""")


def _listbox_groups(page: Any) -> list[dict[str, Any]]:
	"""Structured read of the open panel: kind groups with their option hrefs/texts."""
	return page.evaluate("""() => {
	  const panel = document.querySelector('[data-testid="global-search-dialog"]');
	  if (!panel) return [];
	  return Array.from(panel.querySelectorAll('[role="group"]')).map(g => ({
	    label: g.getAttribute('aria-label') || '',
	    options: Array.from(g.querySelectorAll('[role="option"]')).map(o => ({
	      href: o.getAttribute('href') || '',
	      text: (o.textContent || '').trim().replace(/\\s+/g, ' '),
	    })),
	  }));
	}""")


def _option_count(page: Any, href_fragment: str) -> int:
	return page.evaluate("""(frag) => {
	  const panel = document.querySelector('[data-testid="global-search-dialog"]');
	  if (!panel) return 0;
	  return Array.from(panel.querySelectorAll('[role="option"]'))
	    .filter(o => (o.getAttribute('href') || '').includes(frag)).length;
	}""", href_fragment)


def run_journeys(browser: Any, server: WsServer, binary: Path, project_dir: Path,
                 nd_project_dir: Path, homonyms: dict[str, Any]) -> dict[str, Any]:
	"""Real AC1/AC2/AC3 journeys with CLI readback; MCP asserted only where recorded.

	``project_dir``/``nd_project_dir`` are the run1 HOD/ND seed copies
	(the homonymous pair was created there by CLI before the journeys).
	"""
	results: dict[str, Any] = {}
	mcp = McpClient(binary, project_dir)
	nd_mcp = McpClient(binary, nd_project_dir)

	def record(name: str, fn: Any) -> None:
		try:
			detail = fn() or {}
			results[name] = {"result": "PASS", "detail": detail}
		except Exception as exc:  # noqa: BLE001
			results[name] = {"result": "FAIL", "detail": {"error": f"{type(exc).__name__}: {str(exc)[:500]}"}}
		finally:
			# One journey must not poison the next: close any panel/sheet left open.
			try:
				if page.locator('[data-testid="global-search-dialog"]').count() > 0:
					page.keyboard.press("Escape")
					page.wait_for_selector('[data-testid="global-search-dialog"]', state="detached", timeout=3000)
					page.wait_for_timeout(300)
			except Exception:
				pass
			try:
				if page.locator('[data-testid="studio-task-panel"]').count() > 0:
					page.keyboard.press("Escape")
					page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=3000)
					page.wait_for_timeout(300)
			except Exception:
				pass

	context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
	                              timezone_id="Europe/Madrid", color_scheme="light")
	context.add_init_script("try { localStorage.setItem('hodei.studioNavigation', 'on'); } catch (e) {}")
	page = context.new_page()
	page_errors: list[str] = []
	page.on("pageerror", lambda exc: page_errors.append(str(exc)[:200]))
	try:
		page.clock.set_fixed_time(FIXED_TIME_UTC)
	except Exception:
		pass
	page.goto(server.address + "/projects/hod/board")
	page.wait_for_selector('[data-testid="studio-topbar"]', timeout=30000)
	page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
	page.wait_for_timeout(1100)
	search_input = page.locator('[data-testid="global-search-input"]')

	def close_panel() -> None:
		page.wait_for_selector('[data-testid="global-search-dialog"]', state="detached", timeout=15000)
		page.wait_for_timeout(400)

	def open_panel_via_button() -> dict[str, Any]:
		page.locator('[data-testid="studio-search-open"]').click(timeout=10000)
		page.wait_for_selector('.studio-search-panel', timeout=15000)
		page.wait_for_timeout(500)
		return _active_identity(page)

	# AC2: two homonymous tasks, choose the ND one by project, back with Escape.
	def journey_homonyms() -> dict[str, Any]:
		hod_id = homonyms["HOD"]["task_id"]
		nd_id = homonyms["ND"]["task_id"]
		page.keyboard.press("Control+k")
		page.wait_for_selector('.studio-search-panel', timeout=15000)
		page.wait_for_timeout(400)
		focus_on_open = _active_identity(page)
		assert focus_on_open.get("testid") == "global-search-input", focus_on_open
		search_input.fill(HOMONYM_TOKEN)
		page.wait_for_function(
			"""(token) => Array.from(document.querySelectorAll('[role="option"]'))
			  .filter(o => (o.textContent || '').includes(token)).length >= 2""",
			arg=HOMONYM_TITLE, timeout=20000)
		page.wait_for_timeout(600)
		groups = _listbox_groups(page)
		flat = [(g["label"], o["href"], o["text"]) for g in groups for o in g["options"]]
		hod_rows = [row for row in flat if hod_id in row[1]]
		nd_rows = [row for row in flat if nd_id in row[1]]
		assert len(hod_rows) == 1, f"expected one HOD homonym row, got {flat}"
		assert len(nd_rows) == 1, f"expected one ND homonym row, got {flat}"
		assert "Hodei Boards" in hod_rows[0][0], hod_rows
		assert "NextDraw" in nd_rows[0][0], nd_rows
		nd_href = nd_rows[0][1]
		# Choose the ND homonym by its real link (its group names the project).
		page.locator(f'a[role="option"][href="{nd_href}"]').click(timeout=10000)
		page.wait_for_url(lambda url: "/projects/nd/" in url and nd_id in url, timeout=20000)
		page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=20000)
		page.wait_for_timeout(900)
		url_opened = page.url
		sheet_title = page.locator('[data-testid="studio-task-title"]').input_value()
		assert sheet_title == HOMONYM_TITLE, sheet_title
		page.keyboard.press("Escape")
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=15000)
		page.wait_for_timeout(600)
		url_after_escape = page.url
		active_after = _active_identity(page)
		# The sheet opened by cross-project navigation has no usable opener, so closing it must
		# return focus to the page's <main> (patch 0040), never strand it on <body>.
		assert active_after.get("tag") == "MAIN", f"focus after sheet Escape is not on main: {active_after}"
		cli_hod = cli_task_view(binary, project_dir, hod_id)
		cli_nd = cli_task_view(binary, nd_project_dir, nd_id)
		assert cli_hod.get("title") == HOMONYM_TITLE and cli_nd.get("title") == HOMONYM_TITLE
		mcp_text = nd_mcp.task_view_text(nd_id)
		assert HOMONYM_TITLE in mcp_text, mcp_text[:300]
		return {
			"focus_on_open": focus_on_open,
			"groups": groups,
			"hod_row": hod_rows[0], "nd_row": nd_rows[0],
			"url_opened": url_opened, "sheet_title": sheet_title,
			"url_after_escape": url_after_escape, "active_after_escape": active_after,
			"cli_titles": [cli_hod.get("title"), cli_nd.get("title")],
			"mcp_nd_contains_title": True,
		}

	# AC1/AC2: Escape from the panel returns focus to the topbar search button.
	def journey_escape_focus_back() -> dict[str, Any]:
		url_before = page.url
		focus_on_open = open_panel_via_button()
		assert focus_on_open.get("testid") == "global-search-input", focus_on_open
		# The sidebar keeps the last search text across opens; clear it to
		# reach the empty state whose suggestions these are.
		search_input.fill("")
		page.wait_for_selector('[data-testid="studio-search-section-library"]', timeout=10000)
		page.wait_for_timeout(400)
		# The empty panel offers the grouped section suggestions.
		sections = page.locator(".studio-search-hit").all_text_contents()
		assert any("Biblioteca" in s for s in sections), sections
		assert any("Tareas" in s for s in sections), sections
		page.keyboard.press("Escape")
		close_panel()
		active = _active_identity(page)
		assert active.get("testid") == "studio-search-open", active
		assert page.url == url_before, (url_before, page.url)
		return {"focus_on_open": focus_on_open, "sections_seen": [s.strip() for s in sections][:20],
		        "active_after_escape": active, "url": page.url}

	# AC3 negative: a late answer for another project never substitutes the
	# current result. ND search responses are delayed 1.5 s; after the first
	# (homonym) answer lands, a new query must not keep showing its rows.
	def journey_late_response() -> dict[str, Any]:
		def delay_nd(route: Any) -> None:
			time.sleep(1.5)
			route.continue_()

		page.route("**/projects/nd/api/search*", delay_nd)
		timings: dict[str, float] = {}
		try:
			page.keyboard.press("Control+k")
			page.wait_for_selector('.studio-search-panel', timeout=15000)
			page.wait_for_timeout(400)
			start = time.monotonic()
			search_input.fill(HOMONYM_TOKEN)
			page.wait_for_function("""(token) => Array.from(document.querySelectorAll('[role="option"]'))
			  .filter(o => (o.getAttribute('href') || '').includes('/projects/nd/') && (o.textContent || '').includes(token)).length >= 1""",
				arg=HOMONYM_TITLE, timeout=20000)
			timings["first_answer_after_fill_s"] = round(time.monotonic() - start, 2)
			nd_before = _option_count(page, "/projects/nd/")
			assert nd_before >= 1, f"ND homonym row missing before retype: {_listbox_groups(page)}"
			search_input.fill("Tarea homonima inexistente")
			# While the new (also delayed) search runs, the stale ND rows are gone.
			page.wait_for_function("""() => {
			  const panel = document.querySelector('[data-testid="global-search-dialog"]');
			  if (!panel) return false;
			  const status = panel.querySelector('.studio-search-status');
			  const stale = Array.from(panel.querySelectorAll('[role="option"]'))
			    .filter(o => (o.getAttribute('href') || '').includes('/projects/nd/')).length;
			  return stale === 0 && !!status && (status.textContent || '').includes('Buscando');
			}""", timeout=8000)
			stale_check = {"nd_options_while_searching": _option_count(page, "/projects/nd/"),
			               "status_text": (page.locator(".studio-search-status").text_content() or "").strip()}
			# Let the delayed empty answer land; still no ND homonym substitution.
			page.wait_for_timeout(2200)
			after = _listbox_groups(page)
			assert _option_count(page, "/projects/nd/") == 0, after
			search_input.fill("expediente")
			page.wait_for_function("""() => Array.from(document.querySelectorAll('[role="option"]'))
			  .some(o => (o.textContent || '').toLowerCase().includes('expediente'))""", timeout=20000)
			page.wait_for_timeout(500)
			final_groups = _listbox_groups(page)
			return {"timings": timings, "nd_options_before_retype": nd_before,
			        "while_searching": stale_check, "groups_after_empty": after,
			        "groups_final_expediente": final_groups}
		finally:
			page.unroute("**/projects/nd/api/search*")
			if page.locator('[data-testid="global-search-dialog"]').count() > 0:
				page.keyboard.press("Escape")
				close_panel()

	# AC3 negative: undo/redo only with a valid revision and confirmed effect.
	# Rust has no global undo stack, so the buttons stay disabled even after
	# writes (the homonyms exist by now) and clicking them changes nothing.
	def journey_undo_redo_disabled() -> dict[str, Any]:
		undo = page.locator('[data-testid="studio-history-undo"]')
		redo = page.locator('[data-testid="studio-history-redo"]')
		before = cli_task_view(binary, project_dir, "HOD-101").get("title")
		detail = {
			"undo_disabled": undo.is_disabled(), "redo_disabled": redo.is_disabled(),
			"undo_title": undo.get_attribute("title"), "redo_title": redo.get_attribute("title"),
			"undo_aria": undo.get_attribute("aria-label"), "redo_aria": redo.get_attribute("aria-label"),
		}
		assert detail["undo_disabled"] and detail["redo_disabled"], detail
		assert "sin revisión" in (detail["undo_title"] or ""), detail
		# The reason must travel in the accessible name, not only in the title (patch 0041).
		assert "sin revisión" in (detail["undo_aria"] or ""), detail
		assert "sin revisión" in (detail["redo_aria"] or ""), detail
		page.evaluate("""() => {
		  for (const id of ['studio-history-undo', 'studio-history-redo']) {
		    document.querySelector(`[data-testid="${id}"]`)?.dispatchEvent(new MouseEvent('click', {bubbles: true}));
		  }
		}""")
		page.wait_for_timeout(400)
		after = cli_task_view(binary, project_dir, "HOD-101").get("title")
		assert before == after, (before, after)
		detail["hod101_title_before"] = before
		detail["hod101_title_after"] = after
		return detail

	# AC1: theme switch in the topbar toggles the frame theme and back.
	def journey_theme() -> dict[str, Any]:
		toggle = page.locator('[data-testid="studio-theme-toggle"]')
		assert toggle.count() == 1
		dark_before = page.evaluate("document.documentElement.classList.contains('dark')")
		toggle.click(timeout=10000)
		page.wait_for_timeout(400)
		dark_after_on = page.evaluate("document.documentElement.classList.contains('dark')")
		toggle.click(timeout=10000)
		page.wait_for_timeout(400)
		dark_after_off = page.evaluate("document.documentElement.classList.contains('dark')")
		assert dark_after_on != dark_before, (dark_before, dark_after_on)
		assert dark_after_off == dark_before, (dark_before, dark_after_off)
		return {"dark_before": dark_before, "dark_after_on": dark_after_on, "dark_after_off": dark_after_off}

	# AC1: settings gear opens the real settings page; rail returns to the board.
	def journey_settings() -> dict[str, Any]:
		page.locator('[data-testid="studio-settings-open"]').click(timeout=10000)
		page.wait_for_url(lambda url: url.rstrip("/").endswith("/settings"), timeout=15000)
		page.wait_for_timeout(900)
		url_settings = page.url
		heading = page.locator("h1").first.text_content() or ""
		page.locator('[data-testid="studio-nav-board"]').click(timeout=10000)
		page.wait_for_url(lambda url: "/board" in url, timeout=15000)
		page.wait_for_selector('[data-testid="studio-task-card"]', timeout=15000)
		page.wait_for_timeout(600)
		return {"url_settings": url_settings, "settings_heading": heading.strip(),
		        "url_back": page.url}

	# AC1: a section suggestion opens its real (declared) destination.
	def journey_section_suggestion() -> dict[str, Any]:
		open_panel_via_button()
		search_input.fill("")
		page.wait_for_selector('[data-testid="studio-search-section-library"]', timeout=10000)
		page.wait_for_timeout(400)
		page.locator('[data-testid="studio-search-section-library"]').click(timeout=10000)
		close_panel()
		page.wait_for_timeout(700)
		url_library = page.url
		body_text = page.locator("body").inner_text(timeout=10000)
		assert "/library" in url_library, url_library
		assert "R9-12" in body_text, body_text[:400]
		page.locator('[data-testid="studio-nav-board"]').click(timeout=10000)
		page.wait_for_url(lambda url: "/board" in url, timeout=15000)
		page.wait_for_selector('[data-testid="studio-task-card"]', timeout=15000)
		page.wait_for_timeout(500)
		return {"url_library": url_library, "declared_r9_12_visible": "R9-12" in body_text}

	# Classic fallback: with Studio off there is no topbar and search stays centered.
	def journey_classic_fallback() -> dict[str, Any]:
		ctx2 = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
		                           timezone_id="Europe/Madrid", color_scheme="light")
		ctx2.add_init_script("try { localStorage.setItem('hodei.studioNavigation', 'false'); } catch (e) {}")
		p2 = ctx2.new_page()
		try:
			p2.clock.set_fixed_time(FIXED_TIME_UTC)
		except Exception:
			pass
		p2.goto(server.address + "/projects/hod/board")
		p2.wait_for_timeout(2500)
		topbar_count = p2.locator('[data-testid="studio-topbar"]').count()
		p2.keyboard.press("Control+k")
		p2.wait_for_selector('[data-testid="global-search-dialog"]', timeout=15000)
		p2.wait_for_timeout(500)
		detail: dict[str, Any] = {
			"topbar_count": topbar_count,
			"studio_panel_count": p2.locator(".studio-search-panel").count(),
			"classic_dialog_count": p2.locator('[data-testid="global-search-dialog"]').count(),
			"classic_title": (p2.locator('[data-testid="global-search-dialog"] h2').first.text_content() or "").strip(),
		}
		p2.keyboard.press("Escape")
		ctx2.close()
		assert topbar_count == 0 and detail["studio_panel_count"] == 0, detail
		assert detail["classic_title"] == "Search", detail
		return detail

	record("homonimas_elegir_por_proyecto", journey_homonyms)
	record("escape_devuelve_foco", journey_escape_focus_back)
	record("respuesta_tardia_no_sustituye", journey_late_response)
	record("deshacer_rehacer_sin_revision", journey_undo_redo_disabled)
	record("tema_desde_cabecera", journey_theme)
	record("ajustes_desde_cabecera", journey_settings)
	record("sugerencia_biblioteca_declared", journey_section_suggestion)
	record("fallback_clasico", journey_classic_fallback)
	results["_page_errors"] = page_errors[:10]
	context.close()
	mcp.close()
	nd_mcp.close()
	return results


def api_checks(server: WsServer, binary: Path, project_dir: Path,
               nd_project_id: str, homonyms: dict[str, Any]) -> dict[str, Any]:
	"""Direct API checks: homonym search per project and a stale-revision PUT."""
	out: dict[str, Any] = {}
	for label, base in (("hod", server.address + "/projects/hod/api/search"),
	                    ("nd", server.address + f"/projects/{nd_project_id}/api/search")):
		url = base + "?query=" + urllib.request.quote(HOMONYM_TOKEN) + "&limit=15"
		with urllib.request.urlopen(url, timeout=20) as resp:
			data = json.loads(resp.read().decode("utf-8"))
		results = data if isinstance(data, list) else (data.get("results") or [])
		task_ids = [str((r.get("task") or {}).get("id")) for r in results if r.get("type") == "task"]
		out[f"search_{label}_token"] = {"task_ids": task_ids, "http_status": resp.status}
	out["search_hod_has_homonym"] = homonyms["HOD"]["task_id"] in out["search_hod_token"]["task_ids"]
	out["search_nd_has_homonym"] = homonyms["ND"]["task_id"] in out["search_nd_token"]["task_ids"]

	req = urllib.request.Request(
		server.address + "/projects/hod/api/tasks/HOD-101",
		data=json.dumps({"title": "Titulo con revision obsoleta",
		                 "expectedRevision": "0" * 64}).encode("utf-8"),
		headers={"Content-Type": "application/json"},
		method="PUT",
	)
	try:
		with urllib.request.urlopen(req, timeout=20) as resp:
			out["stale_revision_update"] = {"http_status": resp.status,
			                                "body": resp.read().decode("utf-8", "replace")[:600]}
	except urllib.error.HTTPError as exc:
		out["stale_revision_update"] = {"http_status": exc.code,
		                                "body": exc.read().decode("utf-8", "replace")[:600]}
	try:
		out["hod101_after"] = {"title": cli_task_view(binary, project_dir, "HOD-101").get("title")}
	except Exception as exc:  # noqa: BLE001
		out["hod101_after"] = {"error": str(exc)[:200]}
	return out


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	# Per-line strip: the first porcelain line loses its leading XY space to
	# git_text's trimming on some runs, which once produced a false breach.
	lines = [line.strip() for line in raw.splitlines() if "compat/evidence/hdb-310" not in line]
	return "\n".join(lines)


EXCEPTIONS = [
	"Region entregada: «board» es la banda de la cabecera y «buscar» es el panel lateral. La superficie del tablero bajo el panel (R9-04), el rail (R9-02) y la hoja de ficha (R9-07) no se comparan; en «buscar» la cabecera atenuada bajo el fondo se compara como estado «board».",
	"Pildora de ambito: el prototipo muestra «Demo local» (su almacen en el navegador); el candidato sirve datos locales reales desde Rust y la pildora dice «Modo local». No hay equivalencia honesta de la etiqueta demo; su coste mide el slice miga.",
	"Deshacer/rehacer deshabilitados: Rust no ofrece una pila global de deshacer (solo revisiones por tarea con expectedRevision y compensaciones por cambio propuesto), asi que la cabecera no tiene una revision valida global que deshacer ni efecto que confirmar. Los botones estan presentes, con el motivo en su nombre accesible y el title, y nunca simulan el efecto; el recorrido lo prueba tras escrituras reales (homonimas creadas por CLI). La aceptacion de esta excepcion AC3 la registra el supervisor en el backlog al cerrar, no se da por AC3 funcional.",
	"En «buscar» con texto, las sugerencias de destino son enlaces del panel fuera del listbox de resultados (el listbox conserva las opciones reales con flechas); el estado vacio, que es el de las referencias Visual.csv, muestra las 18 secciones del prototipo en su orden como hits.",
	"Tema duplicado en el marco: el toggle compacto de la fila de marca del rail (HDB-309) y el de la cabecera comparten el mismo ThemeContext; ambos reflejan y cambian el mismo tema.",
	"Lector de pantalla real: NOT_RUN (sin lector de pantalla en el entorno; queda la evidencia de foco, teclado y ARIA de los recorridos).",
]


def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB310 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB310 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB310 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb310-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-310",
		"alcance": "R9-03 cabecera, busqueda y navegacion de retorno Studio (miga, buscar, historial, tema, ajustes; panel Ctrl K)",
		"metodo": {
			"regions": "board = topbar band cut from measured prototype topbar rect (rail excluded); buscar = side panel x=[W-540,W) desktop / full viewport mobile (dimmed board excluded)",
			"bands": "board: fila-menu/fila-acciones at the mobile menu rect (single barra band on desktop); buscar: cabecera/campo/sugerencias cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile",
			"flats": f"median RGB patches within +/-{FLAT_TOLERANCE} per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel in Playwright against the Rust-served binary; homonym pair created by CLI; writes re-read by CLI (task view --json); MCP (task_view over stdio) asserted only to contain the ND homonym title; late ND search response delayed 1.5s by route interception",
		},
	}
	user_backlog_before = tree_fingerprint(REPO_ROOT / "backlog")
	repo_status_before = _repo_status_excluding_evidence()
	journeys: dict[str, Any] = {}
	negatives_api: dict[str, Any] = {}
	homonym_records: dict[str, Any] = {}
	run1_cases: list[dict[str, Any]] = []
	run2_cases: list[dict[str, Any]] = []
	cli_run1: dict[str, Any] = {}
	cli_run2: dict[str, Any] = {}
	candidate_styles: dict[str, Any] = {}
	try:
		visual_rows, manifest = load_visual(kit_root)
		kit_check = verify_references(kit_root, manifest)
		manifest_doc = {
			"visual_rows": len(visual_rows),
			"unique_references": len(manifest),
			"r9_01_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-01"),
			"r9_02_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-02"),
			"r9_03_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-03"),
			"r9_04_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-04"),
			"r9_07_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-07"),
			"r9_28_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-28"),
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
				styles_ctx = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
				                                 timezone_id="Europe/Madrid", color_scheme="light")
				styles_ctx.add_init_script("try { localStorage.setItem('hodei.studioNavigation', 'on'); } catch (e) {}")
				spage = styles_ctx.new_page()
				spage.goto(server1.address + "/projects/hod/board")
				spage.wait_for_selector('[data-testid="studio-topbar"]', timeout=30000)
				spage.wait_for_timeout(900)
				candidate_styles = style_probe(spage, CANDIDATE_STYLE_SELECTORS)
				styles_ctx.close()
				homonym_records = create_homonyms(Path(binary), work_root, id_map)
				project_dir1 = copy1 / id_map["projects"]["HOD"]["dir"]
				nd_dir1 = copy1 / id_map["projects"]["ND"]["dir"]
				journeys = run_journeys(browser, server1, Path(binary), project_dir1, nd_dir1, homonym_records)
				negatives_api = api_checks(server1, Path(binary), project_dir1, "nd", homonym_records)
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
				"prototype_styles_board_1440": proto["styles_board_1440"],
				"candidate_styles_board_1440": candidate_styles,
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
		receipt["homonyms"] = homonym_records
		receipt["negatives_api"] = negatives_api
		receipt["seed_cli"] = {"run1": {k: cli_run1.get(k) for k in ("checked", "mismatches") if k in cli_run1},
		                       "run2": {k: cli_run2.get(k) for k in ("checked", "mismatches") if k in cli_run2}}
		journey_failures = [name for name, entry in journeys.items()
		                    if name != "_page_errors" and entry.get("result") != "PASS"]
		if journey_failures:
			integrity_failures.append(f"journey failures: {journey_failures}")
		if journeys.get("_page_errors"):
			integrity_failures.append(f"page errors during journeys: {journeys['_page_errors']}")
		if negatives_api and not (negatives_api.get("search_hod_has_homonym")
		                          and negatives_api.get("search_nd_has_homonym")):
			integrity_failures.append(f"API homonym search check failed: {negatives_api}")
		receipt["exceptions"] = EXCEPTIONS
		receipt["not_run"] = [
			"lector de pantalla real (sin SR en el entorno; evidencia de foco/teclado/ARIA en journeys)",
			"deshacer/rehacer con efecto real: no implementado por ausencia de pila global en Rust (botones deshabilitados, ver excepciones)",
		]
		receipt["risks"] = [
			"La cabecera es global del marco: en paginas distintas del tablero desplaza su contenido 60px (2 filas en movil); la miga de propietario de PageHeader se oculta en Studio para no duplicarla.",
			"El toggle de tema existe tambien en la fila de marca del rail (HDB-309); ambos comparten contexto y permanecen sincronizados.",
			"La restauracion de foco al cerrar el panel depende del boton que lo abrio (capturado al abrir); si ese boton deja de existir, el foco no se fuerza a otro control.",
		]
		product_pass = bool(
			counts_ok
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run1_cases)
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2_cases)
			and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
			and not journey_failures
			and negatives_api.get("search_hod_has_homonym")
			and negatives_api.get("search_nd_has_homonym")
		)
		receipt["verdict"] = "PASS" if product_pass else "FAIL"
		receipt["verdict_detail"] = (
			"topbar/panel regions within R9-03 tolerances and journeys pass"
			if product_pass else
			"topbar/panel diverges from Studio or a journey failed; see visual cases, journeys and exceptions (pill label decomposed in element_slices)"
		)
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
		print(f"HDB310 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB310 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB310 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB310 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB310-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-310", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb310-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/board-1440.png"
		ref_path = root / rel
		ref_path.parent.mkdir(parents=True)
		payload = b"\x89PNG synthetic reference bytes"
		ref_path.write_bytes(payload)
		import hashlib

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

		with tempfile.TemporaryDirectory(prefix="hdb310-region-") as tmp:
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
			ok_same = region_compare310(ref_p, same_p, (0, 0, 400, 200), "board")
			ok_shift = region_compare310(ref_p, shifted_p, (0, 0, 400, 200), "board")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			land = {"pill": {"x": 20, "y": 20, "w": 40, "h": 20}, "scope": None, "menu": None,
			        "search": None, "undo": None, "redo": None, "sep": None, "theme": None,
			        "settings": None}
			ok_sliced = region_compare310(ref_p, sliced_p, (0, 0, 400, 200), "board", None, land, land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-miga", groups.get("miga", {}).get("pixels_over") == 800, str(groups.get("miga", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB310-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB310-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB310-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB310-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB310-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB310-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB310-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-03 topbar and search harness and receipt (HDB-310).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB310_KIT", "/tmp/muse-r9-hdb310")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-310")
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
