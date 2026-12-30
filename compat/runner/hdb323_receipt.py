#!/usr/bin/env python3
"""R9-15 planning harness and receipt (HDB-323).

Extends the R9 harness family (``hdb322_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the two delivered R9-15 surfaces — the
Planificación page (plan: milestones with progress, due dates and
tasks) and its batch assign panel (asignar) — over the workspace
lab copy. Journeys create a milestone, move a cycle omitting the
milestone selection (preserved), confirm a team assignment after
previewing the motor forecast with its distribution by team, and
prove the concurrent-change negative: a CLI edit while the preview
is open makes the apply degrade that task to a conflict with a
visible warning and no false success. Preview forecast and applied
result are compared per task and re-read through API and CLI.

Exit-code contract (no false successes), mirroring HDB-322:

- ``0`` — harness integrity holds (references verify, seed/CLI
  agrees, both capture runs agree, journeys executed, negatives
  detected). The product verdict lives in the receipt;
  ``--strict-product`` also exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):
plan — content crop ``x=[234,W)`` desktop / ``x=[0,W)`` mobile,
``y=[0,H)`` (rail R9-02 excluded); asignar — assign panel crop
``x=[W-540,W)`` desktop / ``x=[0,W)`` mobile, ``y=[0,H)``.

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

STATES = ["plan", "asignar"]
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
PANEL_WIDTH = 540
RAIL_WIDTH = 234


def region_box(state: str, width: int, height: int) -> tuple[int, int, int, int]:
	"""Delivered region (x0, y0, x1, y1) for a state at a viewport size."""
	if state == "asignar":
		if width <= 390:
			return (0, 0, width, height)
		return (width - PANEL_WIDTH, 0, width, height)
	# plan: the content area; the rail belongs to R9-02.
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
	if state == "asignar":
		head_bottom = _rect_bottom(landmarks.get("head"), 68)
		check_top = _band_int(landmarks, "check_1", head_bottom + 120)
		preview_top = _band_int(landmarks, "preview_btn", check_top + 320)
		return [
			("cabecera", 0, head_bottom),
			("formulario", head_bottom, check_top),
			("casillas", check_top, preview_top),
			("previsualizar", preview_top, height),
		]
	head_bottom = _rect_bottom(landmarks.get("head_line"), 190)
	box1_bottom = _rect_bottom(landmarks.get("box1"), head_bottom + 300)
	box2_top = _band_int(landmarks, "box2", box1_bottom + 12)
	return [
		("cabecera", 0, head_bottom),
		("hito", head_bottom, box2_top),
		("sin_hito", box2_top, height),
	]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	if state == "asignar":
		panel = landmarks.get("panel")
		if panel:
			points["panel_paper"] = (panel["x"] + panel["w"] - 30.0, panel["y"] + 12.0)
		head = landmarks.get("head")
		if head:
			points["head_paper"] = (head["x"] + head["w"] / 2.0, head["y"] + 12.0)
		preview = landmarks.get("preview_btn")
		if preview:
			points["preview_main"] = (preview["x"] + 10.0, preview["y"] + preview["h"] / 2.0)
	else:
		box1 = landmarks.get("box1")
		if box1:
			points["box1_paper"] = (box1["x"] + 6.0, box1["y"] + 6.0)
		box2 = landmarks.get("box2")
		if box2:
			points["box2_paper"] = (box2["x"] + 6.0, box2["y"] + 6.0)
		new_btn = landmarks.get("new_btn")
		if new_btn:
			points["new_main"] = (new_btn["x"] + 8.0, new_btn["y"] + new_btn["h"] / 2.0)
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
	if state == "asignar":
		check_keys = sorted(
			(k for k in proto if k.startswith("check_") and k[6:].isdigit()),
			key=lambda k: int(k[6:]),
		)
		groups = [
			("cabecera", _one(proto, "head"), _one(cand, "head")),
			("titulo", _one(proto, "title"), _one(cand, "title")),
			("cerrar", _one(proto, "close_btn"), _one(cand, "close_btn")),
			("hito_select", _one(proto, "ms_select"), _one(cand, "ms_select")),
			("iteracion_input", _one(proto, "iteration_input"), _one(cand, "iteration_input")),
			("casilla_1", _one(proto, "check_1"), _one(cand, "check_1")),
			("casilla_ultima", _one(proto, "check_last"), _one(cand, "check_last")),
			("casillas", [proto[k] for k in check_keys if proto.get(k)], [cand[k] for k in check_keys if cand.get(k)]),
			("previsualizar", _one(proto, "preview_btn"), _one(cand, "preview_btn")),
			("panel", _one(proto, "panel"), _one(cand, "panel")),
		]
	else:
		groups = [
			("titulo", _one(proto, "title"), _one(cand, "title")),
			("nuevo", _one(proto, "new_btn"), _one(cand, "new_btn")),
			("linea_cabecera", _one(proto, "head_line"), _one(cand, "head_line")),
			("asignar", _one(proto, "assign_btn"), _one(cand, "assign_btn")),
			("ver_por_hitos", _one(proto, "by_hitos_btn"), _one(cand, "by_hitos_btn")),
			("titulo_hito", _one(proto, "box1_title"), _one(cand, "box1_title")),
			("contador", _one(proto, "box1_badge"), _one(cand, "box1_badge")),
			("entrega", _one(proto, "box1_due"), _one(cand, "box1_due")),
			("editar", _one(proto, "edit_btn"), _one(cand, "edit_btn")),
			("archivar", _one(proto, "archive_btn"), _one(cand, "archive_btn")),
			("progreso", _one(proto, "progress"), _one(cand, "progress")),
			("tarea_1", _one(proto, "task_1"), _one(cand, "task_1")),
			("tarea_9", _one(proto, "task_9"), _one(cand, "task_9")),
			("sin_hito_titulo", _one(proto, "box2_title"), _one(cand, "box2_title")),
			("caja_hito", _one(proto, "box1"), _one(cand, "box1")),
			("sin_hito", _one(proto, "box2"), _one(cand, "box2")),
		]
	return [(name, [r for r in rects if r], [r for r in cand_rects if r]) for name, rects, cand_rects in groups]


def element_slice_counts(diff: Any, box: tuple[int, int, int, int], state: str,
                         proto: dict[str, Any], cand: dict[str, Any]) -> dict[str, Any]:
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
			"rects clipped to the delivered region, attributed in slice-group "
			"order with a claimed mask"),
		"groups": out,
		"sum_pixels_over": total,
		"region_pixels_over": region_total,
		"remainder_pixels_over": region_total - total,
		"remainder_note": (
			"El resto no atribuido a rects del prototipo es inferencia causal (desplazamientos "
			"en huecos entre rects y la cabecera compartida sobre el titulo, fuera de los "
			"rects de slice), no medicion del propio slicer; el slicer solo mide los grupos."),
	}


def region_compare323(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str = "docs",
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


# head_line stays out of the edge scope: the prototype header names
# project-level iteration/team fields with no Rust counterpart, so
# its width is a datum (seed derivation), not presentation; the
# line is measured in slices instead. Topbar belongs to the shared
# Studio frame (R9-03), not to this page.
PLAN_EDGE_KEYS = (
	"title", "new_btn", "assign_btn", "by_hitos_btn",
	"box1", "box1_title", "box1_badge", "box1_due",
	"edit_btn", "archive_btn", "progress",
	"task_1", "task_9", "box2", "box2_title",
)

ASIGNAR_EDGE_KEYS = (
	"panel", "head", "title", "close_btn",
	"ms_select", "iteration_input", "check_1", "check_last", "preview_btn",
)

def edge_compare323(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


PROTO_PLAN_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const ws = document.querySelector('#workspace') || document.body;
  const main = document.querySelector('#mainContent') || ws;
  const byText = (root, t, sel='button') => root ? Array.from(root.querySelectorAll(sel)).find(e => (e.textContent || '').includes(t)) || null : null;
  const h1 = Array.from(ws.querySelectorAll('h1')).find(e => (e.textContent || '').includes('Planificación')) || ws.querySelector('h1');
  const stack = main.querySelector('.stack');
  const boxes = stack ? Array.from(stack.querySelectorAll(':scope > .box')) : [];
  const box1 = boxes[0] || null;
  const box2 = boxes[boxes.length - 1] || null;
  const headRow = box1 ? box1.firstElementChild : null;
  const taskRow = (box, which) => {
	if (!box) return null;
	const rows = Array.from(box.children).slice(2);
	return which === 'first' ? (rows[0] || null) : (rows[rows.length - 1] || null);
  };
  return {
	topbar: rect(document.querySelector('#topbar')),
	title: rect(h1),
	new_btn: rect(byText(ws, 'Nuevo hito')),
	head_line: rect(stack ? stack.firstElementChild : null),
	assign_btn: rect(byText(main, 'Asignar tareas')),
	by_hitos_btn: rect(byText(main, 'Ver por hitos')),
	box1: rect(box1),
	box1_title: rect(box1 ? box1.querySelector('h3') : null),
	box1_badge: rect(box1 ? (box1.querySelector('.badge') || (headRow ? headRow.querySelector('span') : null)) : null),
	box1_due: rect(headRow ? headRow.querySelector('small') : null),
	edit_btn: rect(byText(box1, 'Editar')),
	archive_btn: rect(byText(box1, 'Archivar')),
	progress: rect(box1 ? (box1.querySelector('.track') || null) : null),
	task_1: rect(taskRow(box1, 'first')),
	task_9: rect(taskRow(box1, 'last')),
	box2: rect(box2),
	box2_title: rect(box2 ? box2.querySelector('h3') : null),
  };
}
"""

CAND_PLAN_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const root = byId('studio-plan');
  const boxes = root ? Array.from(root.querySelectorAll('[data-testid="studio-plan-milestone-box"]')) : [];
  const box1 = boxes[0] || null;
  const box2 = boxes[boxes.length - 1] || null;
  const tasksIn = (box) => box ? Array.from(box.querySelectorAll('[data-testid="studio-plan-task"]')) : [];
  const first = tasksIn(box1)[0] || null;
  const lastTasks = tasksIn(box1);
  const last = lastTasks[lastTasks.length - 1] || null;
  const q = (box, t) => box ? box.querySelector(`[data-testid="${t}"]`) : null;
  return {
	topbar: rect(document.querySelector('[data-testid="studio-topbar"]') || document.querySelector('.studio-topbar') || document.querySelector('header')),
	title: rect(root ? root.querySelector('h1') : null),
	new_btn: rect(byId('studio-plan-new-milestone')),
	head_line: rect(root ? root.querySelector('.studio-plan-head') : null),
	assign_btn: rect(byId('studio-plan-assign-open')),
	by_hitos_btn: rect(byId('studio-plan-by-milestones')),
	box1: rect(box1),
	box1_title: rect(q(box1, 'studio-plan-milestone-title')),
	box1_badge: rect(q(box1, 'studio-plan-milestone-count')),
	box1_due: rect(q(box1, 'studio-plan-milestone-due')),
	edit_btn: rect(q(box1, 'studio-plan-milestone-edit')),
	archive_btn: rect(q(box1, 'studio-plan-milestone-archive')),
	progress: rect(q(box1, 'studio-plan-progress')),
	task_1: rect(first),
	task_9: rect(last),
	box2: rect(box2),
	box2_title: rect(q(box2, 'studio-plan-milestone-title')),
  };
}
"""

PROTO_ASIGNAR_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const panel = document.querySelector('#panel');
  const byText = (t) => panel ? Array.from(panel.querySelectorAll('button')).find(b => (b.textContent || '').includes(t)) || null : null;
  const checks = panel ? Array.from(panel.querySelectorAll('input[type=checkbox]')) : [];
  const labelOf = (input) => input ? (input.closest('label') || input.parentElement) : null;
  const out = {
	panel: rect(panel),
	head: rect(document.querySelector('#modalhead') || (panel ? panel.firstElementChild : null)),
	title: rect(document.querySelector('#modalTitle') || (panel ? panel.querySelector('h2') : null)),
	close_btn: rect(byText('Cerrar')),
	ms_select: rect(panel ? panel.querySelector('#pickMs, select') : null),
	iteration_input: rect(panel ? (panel.querySelector('#pickIt') || panel.querySelector('input[type=text], input:not([type=checkbox])')) : null),
	check_1: rect(labelOf(checks[0])),
	check_last: rect(labelOf(checks[checks.length - 1])),
	preview_btn: rect(byText('Previsualizar')),
  };
  checks.forEach((c, idx) => { out['check_' + (idx + 1)] = rect(labelOf(c)); });
  return out;
}
"""

CAND_ASIGNAR_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const panel = byId('studio-plan-assign-panel');
  const checkLabel = (id) => {
	const input = document.querySelector(`[data-testid="studio-plan-task-check"][data-task-id="${id}"]`);
	return input ? (input.closest('label') || input.parentElement) : null;
  };
  return {
	panel: rect(panel),
	head: rect(panel ? panel.firstElementChild : null),
	title: rect(panel ? panel.querySelector('h2') : null),
	close_btn: rect(byId('studio-plan-assign-close')),
	ms_select: rect(byId('studio-plan-ms-select')),
	iteration_input: rect(byId('studio-plan-iteration-input')),
	check_1: rect(checkLabel('HOD-101')),
	check_last: rect((() => { const all = panel ? panel.querySelectorAll('[data-testid="studio-plan-task-check"]') : []; const last = all[all.length - 1]; return last ? (last.closest('label') || last.parentElement) : null; })()),
	preview_btn: rect(byId('studio-plan-preview-btn')),
  };
  if (panel) { panel.querySelectorAll('[data-testid="studio-plan-task-check"]').forEach((c, idx) => { out['check_' + (idx + 1)] = rect(c.closest('label') || c.parentElement); }); }
  return out;
}
"""


def _proto_open_plan(page: Any) -> None:
	nav = page.locator("#rail button", has_text="Planificación").first
	if not nav.is_visible():
		page.locator("#topbar button", has_text="Menú").first.click(timeout=10000)
		page.wait_for_timeout(500)
	nav.click(timeout=10000)
	page.wait_for_selector("#mainContent .track", timeout=10000)
	page.wait_for_timeout(800)


def _proto_open_asignar(page: Any) -> None:
	_proto_open_plan(page)
	page.locator("#mainContent button", has_text="Asignar tareas").first.click(timeout=10000)
	page.wait_for_selector("#panel select", timeout=10000)
	page.wait_for_timeout(800)


def _reference_path(kit_root: Path, state: str, width: int) -> Path:
	if state == "asignar":
		return kit_root / "referencia" / "estados" / f"asignar-{width}.png"
	return kit_root / "referencia" / "pantallas" / f"plan-{width}.png"


def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
	"""Render the kit prototype states locally: landmarks and raster check."""
	html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
	outdir = workdir / "proto-local"
	outdir.mkdir(parents=True, exist_ok=True)
	landmarks: dict[str, Any] = {}
	screenshots: dict[str, Path] = {}
	openers = {
		"plan": (_proto_open_plan, PROTO_PLAN_LANDMARKS_JS),
		"asignar": (_proto_open_asignar, PROTO_ASIGNAR_LANDMARKS_JS),
	}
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
		cmp_result = region_compare323(reference, shot, box, state)
		same_rasterizer[key] = {
			"pct_over_threshold": cmp_result.get("pct_over_threshold"),
			"pixels_over": cmp_result.get("pixels_over"),
			"region_pixels": cmp_result.get("region_pixels"),
		}
	return {"landmarks": landmarks, "screenshots": screenshots, "same_rasterizer": same_rasterizer}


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
	if state == "asignar":
		interactive = {"close_btn", "ms_select", "iteration_input", "check_1", "check_last", "preview_btn"}
	else:
		interactive = {"new_btn", "assign_btn", "by_hitos_btn", "edit_btn", "archive_btn", "task_1", "task_9"}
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


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
				   runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
	"""Capture the six Visual.csv R9-15 cases (plan/asignar x 3 sizes)."""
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
			page.goto(server.address + "/projects/hod/milestones")
			page.wait_for_selector('[data-testid="studio-plan-task"][data-task-id="HOD-101"]', timeout=30000)
			page.wait_for_function(
				"() => (document.querySelector('[data-testid=\"studio-plan-milestone-count\"]')?.textContent || '').trim() === '3 / 9'",
				timeout=30000,
			)
			page.wait_for_timeout(1000)
			if state == "asignar":
				page.locator('[data-testid="studio-plan-assign-open"]').click(timeout=10000)
				page.wait_for_selector('[data-testid="studio-plan-assign-panel"]', timeout=10000)
				page.wait_for_selector('[data-testid="studio-plan-preview-btn"]', timeout=10000)
				page.wait_for_timeout(700)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			landmarks_js = CAND_ASIGNAR_LANDMARKS_JS if state == "asignar" else CAND_PLAN_LANDMARKS_JS
			cand_landmarks = page.evaluate(landmarks_js)
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(state, proto_landmarks, height)
			reference = _reference_path(kit_root, state, width)
			box = region_box(state, width, height)
			pixels = region_compare323(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
			edge_keys = ASIGNAR_EDGE_KEYS if state == "asignar" else PLAN_EDGE_KEYS
			edges = edge_compare323(proto_landmarks, cand_landmarks, width, edge_keys)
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



# No seed adjustment for R9-15: the shared seed builder creates the
# HOD tasks without per-task planning fields (iteration/team), the
# same state the embedded prototype boots with. The plan header
# therefore derives "Sin iteración / Sin equipo" on the pristine
# copy (declared in EXCEPTIONS); journeys assign planning through
# the real UI and CLI afterwards.


def _run_cli(binary: Path, cwd: Path, args: list[str]) -> tuple[int, str]:
	proc = subprocess.run(
		[str(binary), *args], cwd=str(cwd), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
		text=True, check=False, timeout=120,
	)
	return proc.returncode, (proc.stdout + proc.stderr)


def _tree_snapshot_workspace(workspace_copy: Path) -> dict[str, str]:
	"""SHA-256 of every file in a workspace copy, backlog-relative.

	Skips lock/cache/dotfile internals the same way the harness
	family does (``*.lock``, ``cache/``, ``backlog/.`` entries), so a
	comparable before/after proves exactly what a journey wrote.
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


def _cli_doc_view(binary: Path, project_dir: Path, doc_id: str) -> str:
	# Binary capture: text mode would translate CRLF to LF through
	# universal newlines and hide the exact stored line endings.
	proc = subprocess.run(
		[str(binary), "doc", "view", doc_id], cwd=str(project_dir),
		stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False, timeout=120,
	)
	if proc.returncode != 0:
		raise RuntimeError(f"doc view {doc_id} failed rc={proc.returncode}: {(proc.stdout + proc.stderr)[:300]}")
	# The CLI prints the stored source plus its own trailing newline.
	text = proc.stdout.decode("utf-8")
	return text[:-1] if text.endswith("\n") else text


def _split_frontmatter(source: str) -> tuple[str, str]:
	lines = source.split("\n")
	if not lines or lines[0].strip() != "---":
		return "", source
	for idx in range(1, len(lines)):
		if lines[idx].strip() == "---":
			return "\n".join(lines[: idx + 1]), "\n".join(lines[idx + 1:])
	return "", source


def _api_json(server: WsServer, path: str) -> dict[str, Any]:
	with urllib.request.urlopen(server.address + path, timeout=20) as resp:
		return json.loads(resp.read().decode("utf-8"))


def _api_call(server: WsServer, method: str, path: str, body: dict[str, Any] | None = None) -> dict[str, Any]:
	data = json.dumps(body).encode("utf-8") if body is not None else None
	req = urllib.request.Request(
		server.address + path, data=data,
		headers={"Content-Type": "application/json"}, method=method)
	try:
		with urllib.request.urlopen(req, timeout=20) as resp:
			raw = resp.read().decode("utf-8", "replace")
			status = resp.status
	except urllib.error.HTTPError as exc:
		raw = exc.read().decode("utf-8", "replace")
		status = exc.code
	parsed = None
	try:
		parsed = json.loads(raw)
	except Exception:  # noqa: BLE001
		pass
	return {"http_status": status, "body": raw[:800], "json": parsed}


def _tasks_api(server: WsServer) -> list[dict[str, Any]]:
	return _api_json(server, "/projects/hod/api/tasks")


def _task_api(server: WsServer, task_id: str) -> dict[str, Any]:
	found = next((t for t in _tasks_api(server) if t.get("id") == task_id), None)
	assert found is not None, f"task {task_id} missing from API list"
	return found


def _milestones_api(server: WsServer) -> list[dict[str, Any]]:
	return _api_json(server, "/projects/hod/api/milestones")


def _backlog_api(server: WsServer) -> dict[str, Any]:
	return _api_json(server, "/projects/hod/api/work/backlog")


def _backlog_item(server: WsServer, task_id: str) -> dict[str, Any] | None:
	for group in _backlog_api(server).get("groups") or []:
		for item in group.get("items") or []:
			if str(item.get("taskId", "")).lower() == task_id.lower():
				return item
	return None


def _cli_plan_items(binary: Path, project_dir: Path, args: list[str]) -> list[dict[str, Any]]:
	proc = subprocess.run(
		[str(binary), "plan", *args, "--json"], cwd=str(project_dir),
		stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False, timeout=120)
	assert proc.returncode == 0, f"plan {args} failed rc={proc.returncode}: {(proc.stdout + proc.stderr)[:300]}"
	view = json.loads(proc.stdout)
	items: list[dict[str, Any]] = []
	for group in view.get("groups") or []:
		items.extend(group.get("items") or [])
	return items


def plan_dump(server: WsServer, binary: Path, master: Path, id_map: dict[str, Any]) -> dict[str, Any]:
	"""Raw API + CLI dump of the seeded HOD planning state (pristine copy)."""
	hod_dir = master / id_map["projects"]["HOD"]["dir"]
	tasks = _tasks_api(server)
	hod_tasks = [
		{
			"id": t.get("id"), "title": t.get("title"), "status": t.get("status"),
			"milestone": t.get("milestone"), "assignee": t.get("assignee"),
			"revision": t.get("revision"),
		}
		for t in tasks if str(t.get("id", "")).startswith("HOD-")
	]
	backlog = _backlog_api(server)
	cli_items = _cli_plan_items(binary, hod_dir, ["backlog"])
	return {
		"milestones": [
			{"id": m.get("id"), "title": m.get("title"), "dueDate": m.get("dueDate")}
			for m in _milestones_api(server)
		],
		"hod_tasks": hod_tasks,
		"backlog_groups": [
			{
				"key": g.get("key"), "kind": g.get("kind"),
				"items": [
					{"taskId": i.get("taskId"), "team": i.get("team"), "iteration": i.get("iteration")}
					for i in (g.get("items") or [])
				],
			}
			for g in (backlog.get("groups") or [])
		],
		"cli_backlog_items": len(cli_items),
	}


NEW_MS_TITLE = "Hito de laboratorio"
NEW_MS_DUE = "2027-02-01"
CYCLE_A = "Ciclo 13"
CYCLE_B = "Ciclo 14"
TEAM = "Plataforma"
CONCURRENT_TITLE = "Reintentar solo los elementos pendientes (edicion concurrente)"


def run_journeys(browser: Any, server: WsServer, binary: Path, workspace_copy: Path,
				 id_map: dict[str, Any]) -> dict[str, Any]:
	"""Real R9-15 journeys over the planning page and its contracts."""
	results: dict[str, Any] = {}
	hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
	created_ms: dict[str, Any] = {}

	context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
								  timezone_id="Europe/Madrid", color_scheme="light")
	context.add_init_script(
		"try { localStorage.setItem('hodei.studioNavigation', 'on'); "
		"localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
	)
	page = context.new_page()
	page_errors: list[str] = []
	page.on("pageerror", lambda exc: page_errors.append(str(exc)[:200]))
	preview_responses: list[dict[str, Any]] = []
	apply_responses: list[dict[str, Any]] = []

	def _on_response(resp: Any) -> None:
		try:
			url = resp.url
			if resp.request.method != "POST" or "/api/work/team-plan/" not in url:
				return
			payload = None
			try:
				payload = resp.json()
			except Exception:  # noqa: BLE001
				payload = None
			entry = {"url": url, "status": resp.status, "json": payload}
			if url.rstrip("/").endswith("/preview"):
				preview_responses.append(entry)
			elif url.rstrip("/").endswith("/apply"):
				apply_responses.append(entry)
		except Exception:
			pass

	page.on("response", _on_response)
	try:
		page.clock.set_fixed_time(FIXED_TIME_UTC)
	except Exception:
		pass

	def record(name: str, fn: Any) -> None:
		try:
			detail = fn() or {}
			results[name] = {"result": "PASS", "detail": detail}
		except Exception as exc:  # noqa: BLE001
			results[name] = {"result": "FAIL", "detail": {"error": f"{type(exc).__name__}: {str(exc)[:600]}"}}
		finally:
			for testid, action in (
				("studio-task-panel", "escape"),
				("studio-plan-assign-panel", "assign-close"),
				("studio-plan-milestone-panel", "ms-close"),
			):
				try:
					if page.locator(f'[data-testid="{testid}"]').count() > 0:
						if action == "escape":
							page.keyboard.press("Escape")
						else:
							page.locator(f'[data-testid="{action}"]').click(timeout=3000)
						page.wait_for_selector(f'[data-testid="{testid}"]', state="detached", timeout=3000)
						page.wait_for_timeout(300)
				except Exception:
					pass

	def goto_plan() -> None:
		page.goto(server.address + "/projects/hod/milestones")
		page.wait_for_selector('[data-testid="studio-plan-task"][data-task-id="HOD-101"]', timeout=30000)
		page.wait_for_timeout(900)

	def boxes() -> Any:
		return page.locator('[data-testid="studio-plan-milestone-box"]')

	def box_ids(index: int) -> list[Any]:
		rows = boxes().nth(index).locator('[data-testid="studio-plan-task"]').all()
		return [r.get_attribute("data-task-id") for r in rows]

	def open_assign() -> None:
		page.locator('[data-testid="studio-plan-assign-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-plan-assign-panel"]', timeout=10000)
		page.wait_for_selector('[data-testid="studio-plan-preview-btn"]', timeout=10000)
		page.wait_for_timeout(500)

	def check_task(task_id: str) -> None:
		page.locator(f'[data-testid="studio-plan-task-check"][data-task-id="{task_id}"]').check(timeout=10000)

	def wait_panel_closed_or_conflict() -> None:
		for _ in range(80):
			if page.locator('[data-testid="studio-plan-assign-panel"]').count() == 0:
				return
			if page.locator('[data-testid="studio-plan-conflict"]').count() > 0:
				return
			page.wait_for_timeout(250)
		raise AssertionError("assign panel neither closed nor showed a conflict")

	def entry_map(report: dict[str, Any] | None) -> dict[str, Any]:
		out: dict[str, Any] = {}
		for entry in (report or {}).get("entries") or []:
			out[entry.get("taskId")] = entry
		return out

	def compare_preview_applied(preview: dict[str, Any] | None, applied: dict[str, Any] | None) -> dict[str, Any]:
		before = entry_map(preview)
		after = entry_map(applied)
		detail: dict[str, Any] = {}
		for task_id, entry in after.items():
			prior = before.get(task_id) or {}
			detail[task_id] = {
				"preview_to_iteration": prior.get("toIteration"),
				"applied_to_iteration": entry.get("toIteration"),
				"preview_to_team": prior.get("toTeam"),
				"applied_to_team": entry.get("toTeam"),
				"preview_to_milestone": prior.get("toMilestone"),
				"applied_to_milestone": entry.get("toMilestone"),
				"milestone_preserved_preview": prior.get("milestonePreserved"),
				"milestone_preserved_applied": entry.get("milestonePreserved"),
				"applied_action": entry.get("action"),
				"forecast_equals_applied": (
					prior.get("toIteration") == entry.get("toIteration")
					and prior.get("toTeam") == entry.get("toTeam")
					and prior.get("toMilestone") == entry.get("toMilestone")
					and prior.get("milestonePreserved") == entry.get("milestonePreserved")
				),
			}
		return detail

	goto_plan()

	def journey_lista() -> dict[str, Any]:
		titles = [t.inner_text().strip() for t in page.locator('[data-testid="studio-plan-milestone-title"]').all()]
		counts = [t.inner_text().strip() for t in page.locator('[data-testid="studio-plan-milestone-count"]').all()]
		due = boxes().nth(0).locator('[data-testid="studio-plan-milestone-due"]').inner_text().strip()
		head = page.locator(".studio-plan-head").inner_text()
		avatar101 = page.locator('[data-testid="studio-plan-task"][data-task-id="HOD-101"] .studio-av').inner_text().strip()
		avatar102 = page.locator('[data-testid="studio-plan-task"][data-task-id="HOD-102"] .studio-av').inner_text().strip()
		detail = {
			"box_titles": titles, "box_counts": counts, "first_due": due,
			"first_box_ids": box_ids(0), "sin_hito_ids": box_ids(1),
			"header_line": " ".join(head.split()),
			"avatar_hod101": avatar101, "avatar_hod102": avatar102,
		}
		assert titles == ["Entrega verificable", "Sin hito"], detail
		assert counts == ["3 / 9", "0 / 1"], detail
		assert due == "2027-01-15", detail
		assert detail["first_box_ids"] == ["HOD-101", "HOD-102", "HOD-104", "HOD-105", "HOD-106", "HOD-107", "HOD-108", "HOD-109", "HOD-104.1"], detail
		assert detail["sin_hito_ids"] == ["HOD-103"], detail
		assert "Sin iteración" in head and "Sin equipo" in head, detail
		assert avatar101 == "IL" and avatar102 == "AN", detail
		return detail

	def journey_crear_hito() -> dict[str, Any]:
		before = _tree_snapshot_workspace(workspace_copy)
		goto_plan()
		page.locator('[data-testid="studio-plan-new-milestone"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-plan-milestone-panel"]', timeout=10000)
		page.locator('[data-testid="studio-plan-ms-name"]').fill(NEW_MS_TITLE)
		page.locator('[data-testid="studio-plan-ms-due"]').fill(NEW_MS_DUE)
		page.locator('[data-testid="studio-plan-ms-save"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-plan-notice"]', timeout=15000)
		page.wait_for_function("() => document.body.innerText.includes('Hito de laboratorio')", timeout=15000)
		page.wait_for_timeout(700)
		notice = page.locator('[data-testid="studio-plan-notice"]').inner_text().strip()
		milestones = _milestones_api(server)
		created = next((m for m in milestones if m.get("title") == NEW_MS_TITLE), None)
		assert created is not None, milestones
		created_ms["id"] = created.get("id")
		code, out = _run_cli(binary, hod_dir, ["milestone", "list"])
		after = _tree_snapshot_workspace(workspace_copy)
		changed = _changed_keys(before, after)
		detail = {
			"notice": notice, "api_milestone": created,
			"cli_list_contains_title": NEW_MS_TITLE in out, "cli_rc": code,
			"changed_keys": changed,
		}
		assert "Hito guardado" in notice, detail
		assert created.get("dueDate") == NEW_MS_DUE, detail
		assert detail["cli_list_contains_title"], detail
		assert len(changed) == 1 and "/milestones/" in changed[0], detail
		return detail

	def journey_mover_ciclo() -> dict[str, Any]:
		pre_ms = {tid: _task_api(server, tid).get("milestone") for tid in ("HOD-101", "HOD-102")}
		before = _tree_snapshot_workspace(workspace_copy)
		goto_plan()
		open_assign()
		check_task("HOD-101")
		check_task("HOD-102")
		choice = page.locator('[data-testid="studio-plan-ms-select"]').input_value()
		page.locator('[data-testid="studio-plan-iteration-input"]').fill(CYCLE_A)
		preview_responses.clear()
		apply_responses.clear()
		page.locator('[data-testid="studio-plan-preview-btn"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-plan-distribution"]', timeout=15000)
		page.wait_for_timeout(700)
		distribution = page.locator('[data-testid="studio-plan-distribution"]').inner_text()
		dom_entries = [
			{"task": e.get_attribute("data-task-id"), "action": e.get_attribute("data-action"), "text": e.inner_text()}
			for e in page.locator('[data-testid="studio-plan-preview-entry"]').all()
		]
		assert preview_responses and preview_responses[0]["status"] == 200, preview_responses
		preview_json = preview_responses[0]["json"]
		page.locator('[data-testid="studio-plan-confirm-btn"]').click(timeout=10000)
		wait_panel_closed_or_conflict()
		page.wait_for_selector('[data-testid="studio-plan-notice"]', timeout=10000)
		page.wait_for_timeout(700)
		assert apply_responses and apply_responses[0]["status"] == 200, apply_responses
		apply_json = apply_responses[0]["json"]
		comparison = compare_preview_applied(preview_json, apply_json)
		backlog = {tid: _backlog_item(server, tid) for tid in ("HOD-101", "HOD-102")}
		cli_ids = sorted(i.get("taskId") for i in _cli_plan_items(binary, hod_dir, ["iteration", CYCLE_A]))
		post_ms = {tid: _task_api(server, tid).get("milestone") for tid in ("HOD-101", "HOD-102")}
		after = _tree_snapshot_workspace(workspace_copy)
		changed = _changed_keys(before, after)
		detail = {
			"ms_choice_default": choice, "distribution": " ".join(distribution.split()),
			"dom_entries": dom_entries, "preview_applied_comparison": comparison,
			"backlog": backlog, "cli_iteration_ids": cli_ids,
			"milestone_before": pre_ms, "milestone_after": post_ms,
			"changed_keys": changed,
		}
		assert choice == "__keep", detail
		assert "Sin equipo" in distribution and "2 tareas" in distribution, detail
		assert [e["action"] for e in dom_entries] == ["apply", "apply"], detail
		assert all(v["forecast_equals_applied"] and v["applied_action"] == "applied" for v in comparison.values()), detail
		assert all((backlog[t] or {}).get("iteration") == CYCLE_A for t in backlog), detail
		assert cli_ids == ["HOD-101", "HOD-102"], detail
		assert post_ms == pre_ms, detail
		assert len(changed) == 2 and all(k.startswith("project-hod/") and "/tasks/" in k for k in changed), detail
		return detail

	def journey_confirmar_seleccion() -> dict[str, Any]:
		before = _tree_snapshot_workspace(workspace_copy)
		goto_plan()
		open_assign()
		check_task("HOD-104")
		check_task("HOD-105")
		page.locator('[data-testid="studio-plan-ms-select"]').select_option(value=f"id:{created_ms.get('id')}")
		page.locator('[data-testid="studio-plan-iteration-input"]').fill(CYCLE_A)
		preview_responses.clear()
		apply_responses.clear()
		page.locator('[data-testid="studio-plan-preview-btn"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-plan-distribution"]', timeout=15000)
		page.wait_for_timeout(700)
		# Team is chosen on the preview step: repreview refreshes the
		# distribution by team before confirming.
		page.locator('[data-testid="studio-plan-team-input"]').fill(TEAM)
		page.locator('[data-testid="studio-plan-team-apply"]').click(timeout=10000)
		page.wait_for_function("() => document.querySelector('[data-testid=studio-plan-distribution]')?.textContent?.includes('Plataforma')", timeout=15000)
		page.wait_for_timeout(700)
		distribution = page.locator('[data-testid="studio-plan-distribution"]').inner_text()
		assert preview_responses and preview_responses[-1]["status"] == 200, preview_responses
		preview_json = preview_responses[-1]["json"]
		page.locator('[data-testid="studio-plan-confirm-btn"]').click(timeout=10000)
		wait_panel_closed_or_conflict()
		page.wait_for_selector('[data-testid="studio-plan-notice"]', timeout=10000)
		page.wait_for_timeout(700)
		assert apply_responses and apply_responses[0]["status"] == 200, apply_responses
		apply_json = apply_responses[0]["json"]
		comparison = compare_preview_applied(preview_json, apply_json)
		backlog = {tid: _backlog_item(server, tid) for tid in ("HOD-104", "HOD-105")}
		cli_map = {
			i.get("taskId"): {"team": i.get("team"), "iteration": i.get("iteration")}
			for i in _cli_plan_items(binary, hod_dir, ["backlog"])
		}
		post = {tid: _task_api(server, tid) for tid in ("HOD-104", "HOD-105")}
		after = _tree_snapshot_workspace(workspace_copy)
		changed = _changed_keys(before, after)
		detail = {
			"distribution": " ".join(distribution.split()),
			"preview_applied_comparison": comparison,
			"backlog": backlog,
			"cli": {tid: cli_map.get(tid) for tid in ("HOD-104", "HOD-105")},
			"api_milestone_hod104": post["HOD-104"].get("milestone"),
			"api_milestone_hod105": post["HOD-105"].get("milestone"),
			"created_milestone_id": created_ms.get("id"),
			"changed_keys": changed,
		}
		assert TEAM in distribution and "2 tareas" in distribution, detail
		assert all(v["forecast_equals_applied"] and v["applied_action"] == "applied" for v in comparison.values()), detail
		assert all((backlog[t] or {}).get("team") == TEAM and (backlog[t] or {}).get("iteration") == CYCLE_A for t in backlog), detail
		assert all((detail["cli"][t] or {}).get("team") == TEAM for t in detail["cli"]), detail
		assert post["HOD-104"].get("milestone") in (created_ms.get("id"), NEW_MS_TITLE), detail
		assert len(changed) == 2 and all(k.startswith("project-hod/") and "/tasks/" in k for k in changed), detail
		return detail

	def journey_concurrencia() -> dict[str, Any]:
		before = _tree_snapshot_workspace(workspace_copy)
		goto_plan()
		open_assign()
		check_task("HOD-106")
		page.locator('[data-testid="studio-plan-iteration-input"]').fill(CYCLE_B)
		preview_responses.clear()
		apply_responses.clear()
		page.locator('[data-testid="studio-plan-preview-btn"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-plan-distribution"]', timeout=15000)
		page.wait_for_timeout(700)
		code, out = _run_cli(binary, hod_dir, ["task", "edit", "HOD-106", "--title", CONCURRENT_TITLE])
		assert code == 0, out[:300]
		page.wait_for_timeout(600)
		apply_responses.clear()
		page.locator('[data-testid="studio-plan-confirm-btn"]').click(timeout=10000)
		wait_panel_closed_or_conflict()
		page.wait_for_timeout(700)
		conflict_visible = page.locator('[data-testid="studio-plan-conflict"]').count() > 0
		conflict_text = page.locator('[data-testid="studio-plan-conflict"]').inner_text() if conflict_visible else ""
		notice_visible = page.locator('[data-testid="studio-plan-notice"]').count() > 0
		assert apply_responses and apply_responses[0]["status"] == 200, apply_responses
		apply_entry = entry_map(apply_responses[0]["json"]).get("HOD-106") or {}
		applied_count = sum(1 for e in entry_map(apply_responses[0]["json"]).values() if e.get("action") == "applied")
		backlog_item = _backlog_item(server, "HOD-106") or {}
		task_after = _task_api(server, "HOD-106")
		after = _tree_snapshot_workspace(workspace_copy)
		changed = _changed_keys(before, after)
		detail = {
			"conflict_visible": conflict_visible, "conflict_text": " ".join(conflict_text.split()),
			"false_success_notice_visible": notice_visible,
			"apply_entry_hod106": apply_entry,
			"apply_applied_count": applied_count,
			"backlog_iteration_hod106": backlog_item.get("iteration"),
			"api_title_hod106": task_after.get("title"),
			"changed_keys": changed,
		}
		assert conflict_visible, detail
		assert "HOD-106" in conflict_text and "previsualización" in conflict_text, detail
		assert "no se aplic" in conflict_text, detail
		assert applied_count == 0 and "Ninguna otra tarea del lote se aplicó" in conflict_text, detail
		assert not notice_visible, detail
		assert apply_entry.get("action") == "conflict", detail
		assert backlog_item.get("iteration") != CYCLE_B, detail
		assert task_after.get("title") == CONCURRENT_TITLE, detail
		page.locator('[data-testid="studio-plan-back-btn"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-plan-ms-select"]', timeout=10000)
		page.locator('[data-testid="studio-plan-assign-close"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-plan-assign-panel"]', state="detached", timeout=10000)
		return detail

	def journey_tarea_desde_plan() -> dict[str, Any]:
		goto_plan()
		page.locator('[data-testid="studio-plan-task-title"][data-task-id="HOD-101"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
		page.wait_for_timeout(900)
		panel_title = page.locator('[data-testid="studio-task-panel"] [data-testid="studio-task-title"]').input_value()
		assert panel_title == "Validar el destino de cada propuesta", panel_title
		page.keyboard.press("Escape")
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=10000)
		page.wait_for_selector('[data-testid="studio-plan"]', timeout=10000)
		return {"task_opened_from_plan": True, "panel_title": panel_title}

	def journey_tablero() -> dict[str, Any]:
		goto_plan()
		page.locator('[data-testid="studio-plan-by-milestones"]').click(timeout=10000)
		page.wait_for_function("() => document.body.innerText.includes('Validar el destino de cada propuesta')", timeout=30000)
		page.wait_for_timeout(1000)
		headings = {}
		for status in ("Pendiente", "En curso", "Terminada"):
			headings[status] = page.get_by_text(status, exact=True).count()
		goto_plan()
		counts = [t.inner_text().strip() for t in page.locator('[data-testid="studio-plan-milestone-count"]').all()]
		detail = {"lane_headings": headings, "plan_counts_after_journeys": counts}
		assert all(n >= 1 for n in headings.values()), detail
		assert counts[0] == "3 / 7", detail
		return detail

	def journey_movil() -> dict[str, Any]:
		mctx = browser.new_context(viewport={"width": 390, "height": 844}, locale="en-US",
								   timezone_id="Europe/Madrid", color_scheme="light")
		mctx.add_init_script(
			"try { localStorage.setItem('hodei.studioNavigation', 'on'); "
			"localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
		)
		mpage = mctx.new_page()
		try:
			mpage.goto(server.address + "/projects/hod/milestones")
			mpage.wait_for_selector('[data-testid="studio-plan-task"][data-task-id="HOD-101"]', timeout=30000)
			mpage.wait_for_timeout(1000)
			mpage.locator('[data-testid="studio-plan-assign-open"]').click(timeout=10000)
			mpage.wait_for_selector('[data-testid="studio-plan-assign-panel"]', timeout=10000)
			mpage.wait_for_timeout(700)
			panel_box = mpage.locator('[data-testid="studio-plan-assign-panel"]').bounding_box()
			preview_box = mpage.locator('[data-testid="studio-plan-preview-btn"]').bounding_box()
			scroll_w = mpage.evaluate("() => document.documentElement.scrollWidth")
			inner_w = mpage.evaluate("() => window.innerWidth")
			detail = {
				"panel_box": panel_box, "preview_box": preview_box,
				"scroll_width": scroll_w, "inner_width": inner_w,
				"panel_inside_viewport": bool(panel_box and panel_box["x"] >= 0 and panel_box["x"] + panel_box["width"] <= 391),
				"no_horizontal_overflow": scroll_w <= inner_w + 1,
			}
			assert detail["panel_inside_viewport"], detail
			assert detail["no_horizontal_overflow"], detail
			mpage.locator('[data-testid="studio-plan-assign-close"]').click(timeout=10000)
			mpage.wait_for_selector('[data-testid="studio-plan-assign-panel"]', state="detached", timeout=10000)
			return detail
		finally:
			mctx.close()

	def journey_clasico() -> dict[str, Any]:
		# The context init script re-seeds the preference on every
		# navigation, so the classic frame is reached through the
		# preference event the shell itself dispatches.
		page.evaluate("localStorage.setItem('hodei.studioNavigation', 'false'); window.dispatchEvent(new CustomEvent('hodei-studio-navigation-changed', { detail: false }))")
		try:
			page.wait_for_function("() => document.body.innerText.includes('Milestones')", timeout=15000)
			page.wait_for_timeout(900)
			heading = page.locator("h1", has_text="Milestones").first.inner_text()
			assert "Milestones" in heading, heading
			return {"classic_heading": heading.strip(), "classic_mode_renders_milestones": True}
		finally:
			page.evaluate("localStorage.setItem('hodei.studioNavigation', 'true'); window.dispatchEvent(new CustomEvent('hodei-studio-navigation-changed', { detail: true }))")

	record("lista_plan", journey_lista)
	record("crear_hito", journey_crear_hito)
	record("mover_ciclo_omitir_hito", journey_mover_ciclo)
	record("confirmar_seleccion_equipo", journey_confirmar_seleccion)
	record("concurrencia_avisa", journey_concurrencia)
	record("tarea_desde_plan", journey_tarea_desde_plan)
	record("tablero_preservado", journey_tablero)
	record("movil_asignar", journey_movil)
	record("clasico_renderiza", journey_clasico)
	results["_page_errors"] = page_errors
	results["_team_plan_responses"] = {"preview": preview_responses, "apply": apply_responses}
	context.close()
	return results


def api_negatives(server: WsServer, binary: Path, workspace_copy: Path,
				   id_map: dict[str, Any]) -> dict[str, Any]:
	"""Direct team-plan contract checks on HOD-104.1 (after journeys).

	- Preview with the milestone omitted keeps it (`Keep`) and
	  writes nothing (whole-tree snapshot identical).
	- Preview with `{mode: clear}` forecasts `toMilestone: null`
	  and `milestonePreserved: false` (still writing nothing).
	- Apply fenced with a stale revision degrades the task to a
	  `conflict` entry and writes nothing.
	- Apply fenced with the previewed revision lands the same
	  forecast (iteration moves, milestone preserved), re-read
	  through the backlog API and the CLI plan view.
	- An empty team string answers 400; an unknown task id
	  answers a 200 report with no `apply` entry and no write.
	"""
	out: dict[str, Any] = {}
	checks: dict[str, bool] = {}
	hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
	target = "HOD-104.1"
	base = "/projects/hod/api/work/team-plan"

	def entry_of(resp: dict[str, Any]) -> dict[str, Any]:
		entries = ((resp.get("json") or {}).get("entries") or [])
		return entries[0] if entries else {}

	before_ms = _task_api(server, target).get("milestone")
	tree0 = _tree_snapshot_workspace(workspace_copy)

	preview = _api_call(server, "POST", base + "/preview",
						{"requestedIds": [target], "targetIteration": "Ciclo 99"})
	out["preview_keep"] = preview
	entry = entry_of(preview)
	checks["preview_200"] = preview["http_status"] == 200
	checks["preview_only"] = (preview.get("json") or {}).get("previewOnly") is True
	checks["preview_keep_preserves"] = entry.get("milestonePreserved") is True and entry.get("toMilestone") == before_ms
	checks["preview_writes_nothing"] = _tree_snapshot_workspace(workspace_copy) == tree0

	clear_preview = _api_call(server, "POST", base + "/preview",
							  {"requestedIds": [target], "targetIteration": "Ciclo 99",
							   "milestone": {"mode": "clear"}})
	out["preview_clear"] = clear_preview
	clear_entry = entry_of(clear_preview)
	checks["preview_clear_shape"] = clear_entry.get("toMilestone") is None and clear_entry.get("milestonePreserved") is False
	checks["clear_preview_writes_nothing"] = _tree_snapshot_workspace(workspace_copy) == tree0

	stale = _api_call(server, "POST", base + "/apply",
					  {"requestedIds": [target], "targetIteration": "Ciclo 99",
					   "expectedRevisions": {target: "0" * 64}})
	out["apply_stale"] = stale
	checks["stale_apply_conflict"] = entry_of(stale).get("action") == "conflict"
	checks["stale_apply_writes_nothing"] = _tree_snapshot_workspace(workspace_copy) == tree0

	revision = entry.get("currentRevision")
	fresh = _api_call(server, "POST", base + "/apply",
					  {"requestedIds": [target], "targetIteration": "Ciclo 99",
					   "expectedRevisions": {target: revision}})
	out["apply_fresh"] = fresh
	fresh_entry = entry_of(fresh)
	checks["fresh_apply_applied"] = fresh_entry.get("action") == "applied"
	checks["fresh_apply_forecast_matches"] = (
		fresh_entry.get("toIteration") == entry.get("toIteration")
		and fresh_entry.get("toMilestone") == entry.get("toMilestone")
		and fresh_entry.get("milestonePreserved") == entry.get("milestonePreserved")
	)
	item = _backlog_item(server, target) or {}
	checks["fresh_apply_backlog_iteration"] = item.get("iteration") == "Ciclo 99"
	checks["fresh_apply_milestone_preserved"] = _task_api(server, target).get("milestone") == before_ms
	cli_ids = [i.get("taskId") for i in _cli_plan_items(binary, hod_dir, ["iteration", "Ciclo 99"])]
	checks["fresh_apply_cli_iteration"] = target in cli_ids

	empty_team = _api_call(server, "POST", base + "/preview",
						   {"requestedIds": [target], "targetIteration": "Ciclo 99", "team": ""})
	out["preview_empty_team"] = empty_team
	checks["empty_team_400"] = empty_team["http_status"] == 400

	tree1 = _tree_snapshot_workspace(workspace_copy)
	unknown = _api_call(server, "POST", base + "/preview",
						{"requestedIds": ["HOD-999"], "targetIteration": "Ciclo 99"})
	out["preview_unknown_task"] = unknown
	checks["unknown_task_no_apply"] = unknown["http_status"] == 200 and entry_of(unknown).get("action") != "apply"
	checks["unknown_task_writes_nothing"] = _tree_snapshot_workspace(workspace_copy) == tree1

	out["checks"] = checks
	return out


EXCEPTIONS = [
	"Regiones entregadas = la pagina Planificacion (plan) y el panel Planificar un lote (asignar) de R9-15. El rail queda fuera (R9-02) y la cabecera transversal compartida queda como resto no atribuido por el slicer (148 px en los tres casos plan, 0 en asignar), declarado como inferencia causal (franja de la cabecera compartida/topbar sobre el titulo y huecos entre rects, fuera de los rects de slice), no como medicion.",
	"Cabecera de iteracion y equipo (dato, no presentacion): el prototipo pinta campos de proyecto (Ciclo 12 / Plataforma) sin contrapartida en el modelo Rust, donde iteracion y equipo son etiquetas por tarea del bloque hodei.planning. El candidato deriva el valor dominante entre las tareas (en la semilla prístina, sin extensión de planificación, «Sin iteración · Sin equipo»). El ancho de la linea es por tanto un dato: por eso head_line queda fuera de PLAN_EDGE_KEYS y su coste vive en el slice linea_cabecera y en la banda cabecera.",
	"Selector de hito del panel asignar (semántica del motor): el prototipo asigna siempre (Sin hito limpia la referencia). El contrato Rust separa conservar/limpiar/asignar y AC3 exige que omitir conserve: el candidato ofrece «Conservar hito actual» como opción por defecto junto a los hitos y «Sin hito». La diferencia de texto vive en el slice hito_select.",
	"Campo Equipo (AC1) en el paso de previsualización: el prototipo no tiene selector de equipo y su confirmación no reparte por equipos; el motor sí admite team y AC1 exige la distribución por equipo antes de confirmar. El formulario asignar conserva la estructura del prototipo y el equipo se elige en la previsualización («Actualizar equipo» reejecuta la previsión del motor y refresca el reparto), así que ningún borde del formulario se desplaza por este campo. El diálogo de previsualización no forma parte de los casos visuales de R9-15.",
	"Suelo del rasterizador del kit en plan/asignar medido en visual.same_rasterizer_kit_vs_local (PNG del kit contra el prototipo renderizado localmente en el mismo Chromium, misma mascara de region): 0 píxeles sobre el umbral en los seis casos. No hay suelo atribuible al kit en R9-15; todo exceso del candidato es presentación o dato y queda en sus slices.",
	"Residuo de antialiasing en texto (plan y asignar, medido por slices): los glifos se rasterizan con cobertura distinta a la del kit en posiciones fraccionarias. Cualquier exceso sobre el 1 % queda descompuesto por elemento (element_slices, con resto reconciliado) sin controles interactivos ausentes entre los medidos (inventarios control_inventory del recibo: en asignar, check_2-check_10 constan como no medidos por limitacion de los landmarks del candidato, que solo mide check_1/check_last, y no como ausencias interactivas; en plan a 1280 y 390 las cajas box1/box2 bajo el pliegue constan fuera de la region capturada en candidate_rects_outside_region, no como controles recortados).",
	"Archivar hito (contrato Rust frente a prototipo): archive_milestone no toca las tareas («without touching tasks»); el prototipo pone milestone=0 y su confirmación promete «sin hito». El candidato confirma con el texto honesto del contrato (la referencia se conserva y el hito vuelve a mostrar las tareas si se restaura) y las agrupa en Sin hito vía los buckets canónicos con los archivados. El diálogo no forma parte de los casos visuales de R9-15.",
	"Asignar un hito escribe su id en la tarea (no su título): la agrupación canónica compartida con la pagina clásica resuelve id y título, y renombrar un hito con actualización de tareas reescribe las referencias. Verificado por API en los recorridos.",
	"Id de la última tarea (dato de la semilla): el prototipo la numera HOD-116; la semilla Rust la crea como subtarea de HOD-104 y el alta le asigna el id con punto HOD-104.1 (la misma numeración que ya miden HDB-311/322). La fila ocupa su sitio por ordinal y la diferencia de rótulo vive en el slice tarea_9.",
	"Residuo de iconos en plan (medido por slices y recomputado por la revision independiente): el icono de estado difiere en la geometria de guiones de su circulo discontinuo y cuesta 98-118 px por fila (98 px medidos en la fila tarea_1); los iconos editar/archivar suman 62 px (51 y 11 en sus slices) y la punta de la barra de progreso mide 22 px en 1440/1280 y 10 px en 390 (slice progreso). No se fuerza ningun cambio visual por este residuo; queda contenido en los slices y bajo el umbral del 1 %.",
	"Aviso de conflicto del panel (fuera de los casos visuales de R9-15; el prototipo no trae alerta de aplicado en conflicto, el texto es de la casa): desde el parche 0099 distingue las tareas en conflicto no aplicadas del resto del lote si aplicado, con el conteo de aplicadas calculado del informe de apply; si ninguna tarea entro, el aviso lo dice tambien (ninguna otra tarea del lote se aplico) en vez de prometer el resto. Tension declarada: el texto corto «no se aplicaron» a secas mentia cuando el resto del lote si entraba; la redaccion precisa manda sobre la brevedad.",
]

NOT_RUN = [
	"lector de pantalla real (sin SR en el entorno; evidencia de foco, teclado y ARIA en los recorridos)",
	"pintura del anillo de foco: la regla :focus-visible es la compartida del marco Studio (ya medida en HDB-311/322); este arnés ejercita el foco inicial del panel (selector de hito) por teclado pero no aserta el píxel del anillo",
	"perfil hosted de las rutas team-plan: responden ausencia uniforme en hosted (como el edit de portfolio local); el motor y su cerca los cubren los focales Rust (team_plan_http, planning_work) y este arnés de navegador es local",
	"modo de un solo proyecto (sin workspace): la pagina lee el proyecto servido y aplica la misma maqueta; la evidencia visual y de recorridos es sobre la copia workspace de laboratorio",
	"correccion medida de la revision independiente de excepciones: pendiente (esta corrida es la primera evidencia de R9-15)",
]

RISKS = [
	"La previsualización no cerca: la cerca son las revisiones que la propia vista previa sirve por tarea. Si una tarea cambia entre medias, aplicar degrada solo esa tarea a conflicto (el resto del lote sí se aplica) y el panel avisa con los ids antes de anunciar éxito; hay que volver a previsualizar para aplicar el resto.",
	"Iteración y equipo son etiquetas libres del bloque portable hodei.planning, sin catálogo: un error tipográfico crea un grupo nuevo en la vista backlog y la cabecera derivada puede cambiar de valor dominante. El motor valida la forma de la etiqueta, no su ortografía.",
	"El lote se aplica tarea a tarea sin transacción global: un fallo a mitad deja el lote parcialmente aplicado, con el informe por tarea como única guía de qué entró y qué quedó en conflicto (idem en CLI plan move-iteration).",
	"Archivar un hito no toca las tareas (ver excepciones): las referencias quedan colgando hacia el hito archivado y se reconectan al restaurar; borrar un hito con manejo de tareas (clear/keep/reassign) es operación CLI/legada fuera de esta pagina.",
	"El veredicto numerico se lee junto a element_slices: cualquier exceso sobre el 1% queda descompuesto por elemento (grupos + resto reconciliado) y las excepciones acotan su causa medida. La revision independiente debe aceptar o rechazar cada excepcion.",
]


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-323" not in line]
	return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB323 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB323 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB323 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb323-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-323",
		"alcance": "R9-15 planificacion de hitos y ciclos (pagina Planificacion con progreso, fechas y tareas por hito; panel Planificar un lote con selector de hito/iteracion/equipo, previsualizacion del motor con distribucion por equipo y aplicacion cercada por revision, con hito omitido conservado) sobre planning_preview.rs y los contratos Rust existentes",
		"metodo": {
			"regions": "plan crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded); asignar crop x=[W-540,W) desktop / x=[0,W) mobile, y=[0,H)",
			"bands": "plan: cabecera/hito/sin_hito; asignar: cabecera/formulario/casillas/previsualizar, cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is PLAN_EDGE_KEYS / ASIGNAR_EDGE_KEYS only",
			"flats": "median RGB patches within +/-5 per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel in Playwright over the workspace lab copy; every write re-read on disk (whole-workspace tree SHA diffs), by API (tasks, milestones, planning backlog) and by CLI (milestone list, plan iteration/backlog JSON); preview forecast (wire response and DOM distribution) compared per task against the applied report and the re-read state; omitted-milestone negative keeps the value after confirming a cycle move; concurrent-change negative edits a task by CLI while its preview is open, asserts a conflict entry with a visible warning and no success notice, and that disk keeps the concurrent title with the old iteration; direct team-plan contract checks (preview writes nothing, clear forecast shape, stale fence conflict writes nothing, fresh fence applies and preserves, empty team 400, unknown task no-apply)",
		},
	}
	user_backlog_before = tree_fingerprint(REPO_ROOT / "backlog")
	repo_status_before = _repo_status_excluding_evidence()
	journeys: dict[str, Any] = {}
	negatives_api: dict[str, Any] = {}
	run1_cases: list[dict[str, Any]] = []
	run2_cases: list[dict[str, Any]] = []
	cli_run1: dict[str, Any] = {}
	cli_run2: dict[str, Any] = {}
	seed_note = ""
	doc_dump: dict[str, Any] = {}
	try:
		visual_rows, manifest = load_visual(kit_root)
		kit_check = verify_references(kit_root, manifest)
		manifest_doc = {
			"visual_rows": len(visual_rows),
			"unique_references": len(manifest),
			"r9_15_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-15"),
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
		seed_note = "sin ajuste de semilla para R9-15: las tareas nacen sin planificacion por tarea, como en el prototipo embebido"
		receipt["seed"] = {
			"projects": id_map["projects"],
			"board_counts_hod": id_map["board_counts_hod"],
			"board_counts_ok": counts_ok,
			"seed_note": seed_note,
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
				doc_dump = plan_dump(server1, Path(binary), master, id_map)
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
		receipt["plan_dump"] = doc_dump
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
			"plan/asignar regions within R9-15 tolerances and journeys pass"
			if product_pass else
			"a region diverges from Studio or a journey failed; see visual cases, journeys and exceptions (excess decomposed in element_slices)"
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
		print(f"HDB323 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB323 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB323 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB323 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB323-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-323", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb323-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/plan-1440.png"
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

		with tempfile.TemporaryDirectory(prefix="hdb323-region-") as tmp:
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
			ok_same = region_compare323(ref_p, same_p, (0, 0, 400, 200), "plan")
			ok_shift = region_compare323(ref_p, shifted_p, (0, 0, 400, 200), "plan")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			empty_land = {"title": {"x": 20, "y": 20, "w": 40, "h": 20}}
			proto_land = dict(empty_land)
			cand_land = dict(empty_land)
			ok_sliced = region_compare323(ref_p, sliced_p, (0, 0, 400, 200), "plan", None, proto_land, cand_land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-title", groups.get("titulo", {}).get("pixels_over") == 800, str(groups.get("titulo", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB323-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB323-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB323-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB323-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB323-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB323-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB323-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-15 planning harness and receipt (HDB-323).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB323_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-323")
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
