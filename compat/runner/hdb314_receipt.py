#!/usr/bin/env python3
"""R9-07 task sheet harness and receipt (HDB-314).

Extends the R9-04 harness (``hdb311_receipt.py``), which extends R9-02
(``hdb309_receipt.py``) and R9-01 (``hdb308_receipt.py``): the same kit
reference verification, seed builder and isolation discipline, plus the
delivered sheet region comparison (wide panel, editable title, revision,
five tabs, Detalle grid, fixed footer), the create/edit journeys with
CLI and MCP readback, subtask creation, back-link scroll/focus, the
parallel-edit conflict proof and the reserved-tab checks.

Exit-code contract (no false successes), mirroring HDB-311:

- ``0`` — harness integrity holds (references verify, seed/CLI agrees,
  both capture runs agree, journeys executed, negatives detected). The
  product verdict lives in the receipt; ``--strict-product`` also exits
  ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered region (AC5 tolerances apply only inside it): the wide sheet
itself — desktop ``x=[W-980,W)``, ``y=[0,H)``; mobile ``x=[0,W)``,
``y=[0,H)``. The rail (R9-02), topbar (R9-03) and the collection surface
under the backdrop (R9-04) belong to earlier tasks and are not compared.

Bands inside the region are diagnostic rows cut at DOM landmarks measured
on the prototype rendered locally in this same Chromium: cabecera /
titulo / pestanas / campos / criterios / pie. Cases whose pixel share
exceeds the budget persist an element decomposition (``element_slices``):
masked pixel attribution over the rounded prototype DOM rects (header,
title, meta, tabs, the six grid controls, blocker note, description,
criteria, footer), reconciled against the region total.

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
from hdb308_seed import build_seed  # noqa: E402
from hdb309_receipt import WsServer, inter_woff2_fingerprint, served_inter_fingerprint, style_probe  # noqa: E402
from hdb311_receipt import _pixel_box, _rect_delta, flat_compare  # noqa: E402

STATES = ["detalle", "nueva"]
DETAIL_SEED_KEY = "HOD-101"
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
PANEL_WIDTH = 980


def region_box(width: int, height: int) -> tuple[int, int, int, int]:
	"""Delivered region (x0, y0, x1, y1): the wide sheet itself."""
	if width <= 390:
		return (0, 0, width, height)
	return (width - PANEL_WIDTH, 0, width, height)


def edge_tolerance(width: int) -> float:
	return 6.0 if width <= 390 else 4.0


def _band_int(landmarks: dict[str, Any], key: str, fallback: int) -> int:
	rect = landmarks.get(key) or {}
	return int(round(float(rect["y"]))) if rect else fallback


def bands_from_landmarks(landmarks: dict[str, Any], height: int) -> list[tuple[str, int, int]]:
	"""Diagnostic band rows cut at measured prototype landmark tops."""
	head = landmarks.get("head") or {}
	head_bottom = int(round(float(head["y"]) + float(head["h"]))) if head else 68
	tabs_top = _band_int(landmarks, "tabs", head_bottom + 120)
	grid_labels = landmarks.get("grid_labels") or []
	grid_top = int(round(float(grid_labels[0]["y"]))) if grid_labels else tabs_top + 60
	desc_label = landmarks.get("desc_label") or {}
	desc_top = int(round(float(desc_label["y"]))) if desc_label else grid_top + 200
	crit_top = _band_int(landmarks, "crit_head", desc_top + 140)
	foot_top = _band_int(landmarks, "foot", height)
	return [
		("cabecera", 0, head_bottom),
		("titulo", head_bottom, tabs_top),
		("pestanas", tabs_top, grid_top),
		("campos", grid_top, crit_top),
		("criterios", crit_top, foot_top),
		("pie", foot_top, height),
	]


def flat_points(landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	pill = landmarks.get("meta_pill")
	if pill:
		points["pill_tint"] = (pill["x"] + 3.0, pill["y"] + pill["h"] / 2.0)
	tab = landmarks.get("tab_detalle")
	if tab:
		points["tab_on_tint"] = (tab["x"] + 3.0, tab["y"] + tab["h"] / 2.0)
	note = landmarks.get("note")
	if note:
		points["note_peach"] = (note["x"] + 6.0, note["y"] + note["h"] / 2.0)
	save = landmarks.get("save")
	if save:
		points["save_main"] = (save["x"] + 6.0, save["y"] + save["h"] / 2.0)
	head = landmarks.get("head")
	if head:
		points["head_paper"] = (head["x"] + head["w"] - 90.0, head["y"] + 8.0)
	# Points below the fold (the blocker note on mobile) have no raster to
	# sample in either image; they are omitted instead of sampled empty.
	return {
		name: (cx, cy)
		for name, (cx, cy) in points.items()
		if 2.0 <= cx <= width - 3.0 and 2.0 <= cy <= height - 3.0
	}


def _slice_groups(proto: dict[str, Any], cand: dict[str, Any]) -> list[tuple[str, list[Any], list[Any]]]:
	"""Ordered (name, prototype rects, candidate rects) slice groups."""
	def one(source: dict[str, Any], key: str) -> list[Any]:
		rect = source.get(key)
		return [rect] if rect else []

	groups = [
		("cabecera", one(proto, "head"), one(cand, "head")),
		("titulo", one(proto, "title"), one(cand, "title")),
		("meta", one(proto, "meta"), one(cand, "meta")),
		("pestanas", one(proto, "tabs"), one(cand, "tabs")),
		("rejilla", list(proto.get("grid") or []) + list(proto.get("grid_labels") or []),
		 list(cand.get("grid") or []) + list(cand.get("grid_labels") or [])),
		("nota", one(proto, "note"), one(cand, "note")),
		("descripcion", one(proto, "desc_label") + one(proto, "desc"),
		 one(cand, "desc_label") + one(cand, "desc")),
		("criterios", [proto.get("crit_head")] + list(proto.get("crit_rows") or []),
		 [cand.get("crit_head")] + list(cand.get("crit_rows") or [])),
		("pie", one(proto, "foot"), one(cand, "foot")),
	]
	return [(name, [r for r in rects if r], [r for r in cand_rects if r]) for name, rects, cand_rects in groups]


def element_slice_counts(diff: Any, box: tuple[int, int, int, int],
                         proto: dict[str, Any], cand: dict[str, Any]) -> dict[str, Any]:
	"""Masked pixel attribution over prototype element rects, in order.

	Each pixel over the threshold is attributed to the first slice group
	whose rounded prototype rects (clipped to the delivered region)
	contain it, so the groups plus the remainder reconcile exactly with
	the region total even where rects overlap under the fixed footer.
	"""
	import numpy as np

	rx0, ry0 = box[0], box[1]
	claimed = np.zeros(diff.shape, dtype=bool)
	out: dict[str, Any] = {}
	total = 0
	for name, proto_rects, cand_rects in _slice_groups(proto, cand):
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
			# Per-rect fresh counts (rects inside a group may overlap under
			# the footer; fresh-mask attribution keeps the sum exact).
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
	note = proto.get("note")
	cand_note = cand.get("note")
	desc = proto.get("desc")
	cand_desc = cand.get("desc")
	region_total = int(diff.sum())
	return {
		"method": (
			"pixels with max RGB diff > threshold inside rounded prototype DOM "
			"rects clipped to the delivered region, attributed in order "
			"cabecera/titulo/meta/pestanas/rejilla/nota/descripcion/criterios/pie "
			"with a claimed mask"),
		"groups": out,
		"note_present_prototype": note is not None,
		"note_present_candidate": cand_note is not None,
		"desc_dy_candidate_minus_prototype_px": (
			round(float(cand_desc["y"]) - float(desc["y"]), 2)
			if desc and cand_desc else None),
		"sum_pixels_over": total,
		"region_pixels_over": region_total,
		"remainder_pixels_over": region_total - total,
		"remainder_note": (
			"El resto no atribuido a rects del prototipo es inferencia causal (misma cascada "
			"en huecos entre rects), no medicion del slicer; el slicer solo mide los grupos."),
	}


def region_compare314(reference: Path, candidate: Path, box: tuple[int, int, int, int],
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
		slices = element_slice_counts(diff, box, proto_landmarks, cand_landmarks)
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


PROTO_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const fields = Array.from(document.querySelectorAll('#tiBody .cols .field'));
  const descLabel = Array.from(document.querySelectorAll('#tiBody .field')).find(f => f.querySelector('textarea'));
  const critRow = Array.from(document.querySelectorAll('#tiBody .tiList .row')).find(r => (r.textContent || '').includes('Criterios de aceptación'));
  const critList = critRow?.parentElement;
  const foot = document.querySelector('.tiFoot');
  const footButton = (t) => foot ? Array.from(foot.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith(t)) : null;
  const tabs = document.querySelector('#tiTabs');
  return {
    panel: rect(document.querySelector('#panel')),
    head: rect(document.querySelector('#modalhead')),
    title: rect(document.querySelector('#tiTitle')),
    meta: rect(document.querySelector('.tiMeta')),
    meta_pill: rect(document.querySelector('.tiMeta .pill')),
    tabs: rect(tabs),
    tab_detalle: rect(tabs ? Array.from(tabs.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith('Detalle')) : null),
    grid: fields.map(f => rect(f.querySelector('select, input'))),
    grid_labels: fields.map(f => rect(f)),
    note: rect(document.querySelector('.tiNote')),
    desc: rect(descLabel?.querySelector('textarea')),
    desc_label: rect(descLabel),
    crit_head: rect(critRow),
    crit_rows: critList ? Array.from(critList.querySelectorAll(':scope > .row')).filter(r => r.querySelector('input[type="checkbox"]')).map(r => rect(r)) : [],
    foot: rect(foot),
    save: rect(foot?.querySelector('.main')),
    discard: rect(footButton('Descartar')),
  };
}
"""

CANDIDATE_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const fields = ['studio-task-status','studio-task-assignee','studio-task-priority','studio-task-milestone','studio-task-due','studio-task-labels'].map(byId).filter(Boolean);
  return {
    panel: rect(byId('studio-task-panel')),
    head: rect(document.querySelector('.studio-task-head')),
    title: rect(byId('studio-task-title')),
    meta: rect(document.querySelector('.studio-task-meta')),
    meta_pill: rect(document.querySelector('.studio-task-meta .studio-task-pill')),
    tabs: rect(document.querySelector('.studio-task-tabs')),
    tab_detalle: rect(byId('studio-tab-detalle')),
    grid: fields.map(f => rect(f)),
    grid_labels: fields.map(f => rect(f.closest('label'))),
    note: rect(document.querySelector('.studio-task-note')),
    desc: rect(byId('studio-task-description')),
    desc_label: rect(byId('studio-task-description')?.closest('label')),
    crit_head: rect(document.querySelector('.studio-task-criteria-head')),
    crit_rows: Array.from(document.querySelectorAll('.studio-task-criteria-row')).map(r => rect(r)),
    foot: rect(document.querySelector('.studio-task-foot')),
    save: rect(byId('studio-task-save')),
    discard: rect(byId('studio-task-discard')),
  };
}
"""

CANDIDATE_STYLE_SELECTORS = {
	"title_input": '[data-testid="studio-task-title"]',
	"status_select": '[data-testid="studio-task-status"]',
	"description": '[data-testid="studio-task-description"]',
	"tab_on": '[data-testid="studio-tab-detalle"]',
	"save_main": '[data-testid="studio-task-save"]',
	"pill": ".studio-task-meta .studio-task-pill",
}

PROTOTYPE_STYLE_SELECTORS = {
	"title_input": "#tiTitle",
	"status_select": "#tiBody .cols select",
	"description": "#tiBody textarea",
	"tab_on": "#tiTabs .on",
	"save_main": ".tiFoot .main",
	"pill": ".tiMeta .pill",
}


def edge_compare314(proto: dict[str, Any], cand: dict[str, Any], width: int) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in ("panel", "head", "title", "meta", "tabs", "desc", "foot", "save", "discard"):
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	proto_grid = proto.get("grid") or []
	cand_grid = cand.get("grid") or []
	for i in range(max(len(proto_grid), len(cand_grid))):
		p = proto_grid[i] if i < len(proto_grid) else None
		c = cand_grid[i] if i < len(cand_grid) else None
		d = _rect_delta(p, c)
		deltas[f"grid_{i}"] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


def _open_prototype_detalle(page: Any) -> None:
	page.locator(".taskcard .tasktitle").first.click(timeout=10000)
	page.wait_for_selector("#tiTitle", timeout=10000)
	page.wait_for_timeout(800)


def _open_prototype_nueva(page: Any) -> None:
	page.get_by_role("button", name="Nueva tarea").first.click(timeout=10000)
	page.wait_for_selector("#tiTitle", timeout=10000)
	page.wait_for_timeout(800)


def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
	"""Render the kit prototype sheet locally: landmarks, styles, raster check."""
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
		_open_prototype_detalle(page)
		page.evaluate("document.fonts.ready")
		landmarks[f"detalle-{width}"] = page.evaluate(PROTO_LANDMARKS_JS)
		if width == 1440:
			styles = style_probe(page, PROTOTYPE_STYLE_SELECTORS)
		shot = outdir / f"detalle-{width}.png"
		page.screenshot(path=str(shot), animations="disabled")
		screenshots[f"detalle-{width}"] = shot
		page.evaluate("document.querySelector('#panel')?.close()")
		page.wait_for_timeout(350)
		_open_prototype_nueva(page)
		page.evaluate("document.fonts.ready")
		landmarks[f"nueva-{width}"] = page.evaluate(PROTO_LANDMARKS_JS)
		shot2 = outdir / f"nueva-{width}.png"
		page.screenshot(path=str(shot2), animations="disabled")
		screenshots[f"nueva-{width}"] = shot2
		page.close()
	same_rasterizer: dict[str, Any] = {}
	for key, shot in screenshots.items():
		state, width_s = key.rsplit("-", 1)
		width = int(width_s)
		height = 900 if width == 1440 else 720 if width == 1280 else 844
		box = region_box(width, height)
		reference = kit_root / "referencia" / "pantallas" / f"{key}.png"
		cmp_result = region_compare314(reference, shot, box)
		same_rasterizer[key] = {
			"pct_over_threshold": cmp_result.get("pct_over_threshold"),
			"pixels_over": cmp_result.get("pixels_over"),
			"region_pixels": cmp_result.get("region_pixels"),
		}
	return {"landmarks": landmarks, "screenshots": screenshots, "styles_detalle_1440": styles,
	        "same_rasterizer": same_rasterizer}


def _open_candidate_detalle(page: Any, allocated_id: str) -> None:
	# Exact opener by the card title's aria-label ("Open <id>: ..."): a plain
	# substring match on the card also matches subtask cards (HOD-104 matches
	# HOD-104.1), which silently opened the subtask instead of the parent.
	opener = page.locator(f'a[aria-label^="Open {allocated_id}:"]').first
	if opener.count() == 0:
		card = page.locator('[data-testid="studio-task-card"]').filter(has_text=allocated_id).first
		opener = card.locator(".studio-board-tasktitle")
	opener.click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
	page.wait_for_timeout(1100)


def _open_candidate_nueva(page: Any) -> None:
	page.locator('[data-testid="task-create-open"]').first.click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
	page.wait_for_timeout(900)


def _control_inventory(proto: dict[str, Any], cand: dict[str, Any],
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
		cand_val = cand.get(key)
		if isinstance(proto_val, list):
			if not isinstance(cand_val, list) or any(c is None for c in cand_val) or len(cand_val) != len(proto_val):
				absent.append(key)
		elif cand_val is None:
			absent.append(key)
	interactive_absent = [
		key for key in absent
		if key in ("title", "tabs", "tab_detalle", "save", "discard") or key.startswith("grid")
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
		"note_candidate_present": cand.get("note") is not None,
	}


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str, detail_allocated_id: str) -> list[dict[str, Any]]:
	"""Capture the six Visual.csv R9-07 cases (detalle/nueva x 3 sizes)."""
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
			page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
			page.wait_for_timeout(1100)
			if state == "detalle":
				_open_candidate_detalle(page, detail_allocated_id)
			else:
				_open_candidate_nueva(page)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			cand_landmarks = page.evaluate(CANDIDATE_LANDMARKS_JS)
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(proto_landmarks, height)
			reference = kit_root / "referencia" / "pantallas" / f"{state}-{width}.png"
			box = region_box(width, height)
			pixels = region_compare314(reference, shot, box, bands, proto_landmarks, cand_landmarks)
			edges = edge_compare314(proto_landmarks, cand_landmarks, width)
			flats = flat_compare(reference, shot, flat_points(proto_landmarks, width, height))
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


class McpClient:
	"""Minimal MCP stdio client for the candidate binary (tools/call)."""

	def __init__(self, binary: Path, project_dir: Path) -> None:
		self.proc = subprocess.Popen(
			[str(binary), "mcp", "start", "--cwd", str(project_dir)],
			stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
			text=True, cwd=str(project_dir),
		)
		self._next_id = 0
		self.call("initialize", {
			"protocolVersion": "2024-11-05",
			"capabilities": {},
			"clientInfo": {"name": "hdb314-receipt", "version": "1"},
		})
		self._send({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})

	def _send(self, payload: dict[str, Any]) -> None:
		assert self.proc.stdin is not None
		self.proc.stdin.write(json.dumps(payload) + "\n")
		self.proc.stdin.flush()

	def call(self, method: str, params: dict[str, Any]) -> dict[str, Any]:
		self._next_id += 1
		request_id = self._next_id
		self._send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
		assert self.proc.stdout is not None
		for _ in range(50):
			line = self.proc.stdout.readline()
			if not line:
				raise RuntimeError("MCP server closed the stream")
			try:
				message = json.loads(line)
			except json.JSONDecodeError:
				continue
			if message.get("id") == request_id:
				if "error" in message:
					raise RuntimeError(f"MCP {method} error: {message['error']}")
				return message.get("result") or {}
		raise RuntimeError(f"MCP {method} response not received")

	def task_view_text(self, task_id: str) -> str:
		result = self.call("tools/call", {"name": "task_view", "arguments": {"id": task_id}})
		parts = []
		for block in result.get("content") or []:
			if isinstance(block, dict) and block.get("type") == "text":
				parts.append(str(block.get("text") or ""))
		return "\n".join(parts)

	def close(self) -> None:
		try:
			self.proc.stdin.close()  # type: ignore[union-attr]
		except Exception:
			pass
		try:
			self.proc.terminate()
			self.proc.wait(timeout=10)
		except Exception:
			self.proc.kill()


def _criteria_texts(task: dict[str, Any]) -> tuple[list[str], list[bool]]:
	texts: list[str] = []
	checked: list[bool] = []
	items = task.get("acceptanceCriteria") or task.get("acceptanceCriteriaItems") or []
	for item in items:
		if isinstance(item, dict):
			texts.append(str(item.get("text") or ""))
			checked.append(bool(item.get("checked")))
		else:
			texts.append(str(item))
			checked.append(False)
	return texts, checked


def _api_tasks(server: WsServer) -> list[dict[str, Any]]:
	with urllib.request.urlopen(server.address + "/projects/hod/api/tasks", timeout=20) as resp:
		data = json.loads(resp.read().decode("utf-8"))
	if isinstance(data, dict):
		return list(data.get("tasks") or [])
	return list(data)


def _find_scroller_top(page: Any) -> float:
	return float(page.evaluate("""() => {
	  let el = document.querySelector('[data-testid="studio-task-card"]');
	  while (el) {
	    if (el.scrollHeight > el.clientHeight + 4) return el.scrollTop;
	    el = el.parentElement;
	  }
	  return -1;
	}"""))


def _set_scroller_top(page: Any, value: float) -> float:
	return float(page.evaluate("""([sel, v]) => {
	  let el = document.querySelector(sel);
	  while (el) {
	    if (el.scrollHeight > el.clientHeight + 4) { el.scrollTop = v; return el.scrollTop; }
	    el = el.parentElement;
	  }
	  return -1;
	}""", ['[data-testid="studio-task-card"]', value]))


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


def run_journeys(browser: Any, server: WsServer, binary: Path, project_dir: Path,
                 allocated: dict[str, str]) -> dict[str, Any]:
	"""Real AC2/AC3 journeys with CLI and MCP readback after every write."""
	results: dict[str, Any] = {}
	mcp = McpClient(binary, project_dir)

	def cli_view(task_id: str) -> dict[str, Any]:
		return cli_task_view(binary, project_dir, task_id)

	def record(name: str, fn: Any) -> None:
		try:
			detail = fn() or {}
			results[name] = {"result": "PASS", "detail": detail}
		except Exception as exc:  # noqa: BLE001
			results[name] = {"result": "FAIL", "detail": {"error": f"{type(exc).__name__}: {str(exc)[:400]}"}}
		finally:
			# One journey must not poison the next: close any sheet it left open.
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
	page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
	page.wait_for_timeout(1100)

	def open_task(seed_key: str) -> str:
		task_id = allocated[seed_key]
		_open_candidate_detalle(page, task_id)
		return task_id

	def close_panel() -> None:
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=15000)
		page.wait_for_timeout(500)

	# AC2: create a task from the sheet, contrasted by CLI and MCP.
	def journey_create_task() -> dict[str, Any]:
		_open_candidate_nueva(page)
		title = "Tarea creada desde la ficha Studio"
		page.locator('[data-testid="studio-task-title"]').fill(title)
		options = page.evaluate("""() => Array.from(document.querySelector('[data-testid="studio-task-assignee"]').options).map(o => o.textContent.trim())""")
		pick = next((name for name in ("Mikel", "Nerea", "Ane") if name in options), options[1] if len(options) > 1 else "")
		assert pick, f"no assignee option besides Sin asignar: {options}"
		page.locator('[data-testid="studio-task-assignee"]').select_option(label=pick)
		page.locator('[data-testid="studio-task-due"]').fill("2027-03-15")
		page.locator('[data-testid="studio-task-priority"]').select_option(label="Baja")
		milestone_options = page.evaluate("""() => Array.from(document.querySelector('[data-testid="studio-task-milestone"]').options).map(o => o.textContent.trim()).filter(t => t && t !== 'Sin hito')""")
		if milestone_options:
			page.locator('[data-testid="studio-task-milestone"]').select_option(label=milestone_options[0])
		page.locator('[data-testid="studio-task-labels"]').fill("Contratos, Calidad")
		page.locator('[data-testid="studio-task-description"]').fill("Creada en el recorrido R9-07 para contrastar canales.")
		page.locator('[data-testid="studio-criteria-add"]').click()
		page.locator('[data-testid="studio-criteria-input-0"]').fill("Criterio creado desde la ficha")
		page.locator('[data-testid="studio-criteria-check-0"]').check()
		page.locator('[data-testid="studio-task-save"]').click()
		close_panel()
		created = next((t for t in _api_tasks(server) if t.get("title") == title), None)
		assert created, "created task not found through the API task list"
		new_id = str(created["id"])
		cli = cli_view(new_id)
		texts, checked = _criteria_texts(cli)
		assert cli.get("title") == title, cli.get("title")
		assert (cli.get("assignees") or []) == [pick], cli.get("assignees")
		assert str(cli.get("dueDate") or "").startswith("2027-03-15"), cli.get("dueDate")
		assert str(cli.get("priority") or "").lower() == "baja", cli.get("priority")
		assert set(cli.get("labels") or []) == {"Contratos", "Calidad"}, cli.get("labels")
		assert "Criterio creado desde la ficha" in texts, texts
		assert any(checked) or cli.get("acceptanceCriteriaCompleted") == 1, (texts, checked, cli.get("acceptanceCriteriaCompleted"))
		mcp_text = mcp.task_view_text(new_id)
		assert title in mcp_text, mcp_text[:300]
		assert pick in mcp_text, mcp_text[:300]
		return {"new_id": new_id, "assignee": pick, "cli_status": cli.get("status"),
		        "cli_priority": cli.get("priority"), "cli_due": cli.get("dueDate"),
		        "cli_labels": cli.get("labels"), "mcp_contains": [title, pick]}

	# AC2: create a subtask from Relaciones, saved with the parent edit.
	def journey_create_subtask() -> dict[str, Any]:
		parent_id = open_task("HOD-103")
		page.locator('[data-testid="studio-tab-relaciones"]').click()
		page.wait_for_selector('[data-testid="studio-child-title"]', timeout=10000)
		child_title = "Subtarea creada desde Relaciones"
		page.locator('[data-testid="studio-child-title"]').fill(child_title)
		page.locator('[data-testid="studio-task-save"]').click()
		close_panel()
		child = next((t for t in _api_tasks(server) if t.get("title") == child_title), None)
		assert child, "subtask not found through the API task list"
		assert str(child.get("parentTaskId")) == parent_id, child.get("parentTaskId")
		cli = cli_view(str(child["id"]))
		assert cli.get("title") == child_title, cli.get("title")
		parent_cli = cli_view(parent_id)
		sub_ids = [str(s.get("id") if isinstance(s, dict) else s) for s in (parent_cli.get("subtasks") or [])]
		return {"parent_id": parent_id, "child_id": str(child["id"]),
		        "child_parent": child.get("parentTaskId"), "parent_subtasks_cli": sub_ids}

	# The blocker note renders from real in-store dependencies: HOD-104.1
	# (seed HOD-116) depends on HOD-101, both in the HOD store. HOD-104
	# itself has dependencies=[] in API and CLI (see dependencies_dump).
	def journey_blocker_note() -> dict[str, Any]:
		task_id = open_task("HOD-116")
		page.wait_for_timeout(600)
		note = page.locator(".studio-task-note")
		assert note.count() == 1, f"blocker note not rendered for {task_id}"
		text = note.text_content() or ""
		assert "HOD-101" in text, text
		page.keyboard.press("Escape")
		close_panel()
		return {"opened_seed_key": "HOD-116", "opened_task_id": task_id, "note_text": text.strip()}

	# AC2: edit responsable, dates, priority, labels and criteria on HOD-102.
	def journey_edit_fields() -> dict[str, Any]:
		task_id = open_task("HOD-102")
		before = cli_view(task_id)
		options = page.evaluate("""() => Array.from(document.querySelector('[data-testid="studio-task-assignee"]').options).map(o => o.textContent.trim())""")
		current = (before.get("assignees") or [None])[0]
		pick = next((name for name in ("Mikel", "Nerea", "Ane", "Ilargia") if name in options and name != current), None)
		assert pick, f"no alternative assignee in {options} (current {current})"
		page.locator('[data-testid="studio-task-assignee"]').select_option(label=pick)
		page.locator('[data-testid="studio-task-due"]').fill("2027-05-20")
		page.locator('[data-testid="studio-task-priority"]').select_option(label="Baja")
		page.locator('[data-testid="studio-task-labels"]').fill("Integración, Calidad")
		first_check = page.locator('[data-testid="studio-criteria-check-0"]')
		if not first_check.is_checked():
			first_check.check()
		page.locator('[data-testid="studio-task-save"]').click()
		close_panel()
		cli = cli_view(task_id)
		assert (cli.get("assignees") or []) == [pick], cli.get("assignees")
		assert str(cli.get("dueDate") or "").startswith("2027-05-20"), cli.get("dueDate")
		assert str(cli.get("priority") or "").lower() == "baja", cli.get("priority")
		assert set(cli.get("labels") or []) == {"Integración", "Calidad"}, cli.get("labels")
		texts, checked = _criteria_texts(cli)
		assert any(checked) or (cli.get("acceptanceCriteriaCompleted") or 0) >= 1, (texts, checked)
		mcp_text = mcp.task_view_text(task_id)
		assert pick in mcp_text, mcp_text[:300]
		return {"task_id": task_id, "assignee": pick, "cli_due": cli.get("dueDate"),
		        "cli_priority": cli.get("priority"), "mcp_contains_assignee": True}

	# AC1/AC2: back by Escape keeps board scroll and returns focus to the opener.
	def journey_back_scroll_focus() -> dict[str, Any]:
		_set_scroller_top(page, 150)
		before = _find_scroller_top(page)
		# HOD-105's title is fully inside the scrolled viewport at scroll 150,
		# so returning focus to it needs no browser scroll adjustment (the
		# first card's title sits on the fold edge and focus() nudges by 14px).
		task_id = open_task("HOD-105")
		page.keyboard.press("Escape")
		close_panel()
		after = _find_scroller_top(page)
		active = _active_identity(page)
		focus_ok = "studio-board-tasktitle" in (active.get("className") or "")
		assert before == after, f"board scroll changed {before} -> {after}"
		assert focus_ok, f"focus did not return to card title: {active}"
		return {"task_id": task_id, "scroll_before": before, "scroll_after": after, "active_after_escape": active}

	# AC3: parallel CLI edit while the sheet draft is open; save must not overwrite.
	def journey_conflict() -> dict[str, Any]:
		task_id = open_task("HOD-106")
		draft_title = "Titulo borrador en conflicto Studio"
		page.locator('[data-testid="studio-task-title"]').fill(draft_title)
		proc = subprocess.run([str(binary), "task", "edit", task_id, "--title", "Titulo cambiado por CLI"],
		                      cwd=str(project_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
		                      text=True, timeout=60)
		assert proc.returncode == 0, (proc.stdout + proc.stderr)[:300]
		page.locator('[data-testid="studio-task-save"]').click()
		page.wait_for_selector(".studio-task-conflict", timeout=15000)
		conflict_text = (page.locator(".studio-task-conflict").text_content() or "").strip()
		assert "La versión guardada cambió" in conflict_text, conflict_text
		assert page.locator('[data-testid="studio-task-title"]').input_value() == draft_title
		cli_mid = cli_view(task_id)
		assert cli_mid.get("title") == "Titulo cambiado por CLI", cli_mid.get("title")
		page.keyboard.press("Escape")
		close_panel()
		open_task("HOD-106")
		restored = page.locator('[data-testid="studio-task-title"]').input_value()
		assert restored == draft_title, f"draft not restored after Escape: {restored!r}"
		page.locator('[data-testid="studio-task-discard"]').click()
		page.get_by_role("button", name="Discard changes").click(timeout=10000)
		close_panel()
		active = _active_identity(page)
		assert "studio-board-tasktitle" in (active.get("className") or ""), active
		open_task("HOD-106")
		after_discard = page.locator('[data-testid="studio-task-title"]').input_value()
		assert after_discard == "Titulo cambiado por CLI", after_discard
		page.keyboard.press("Escape")
		close_panel()
		return {"task_id": task_id, "conflict_text": conflict_text,
		        "draft_restored_after_escape": restored == draft_title,
		        "title_after_discard": after_discard,
		        "active_after_discard": active}

	# Negative: empty title on create keeps the sheet open and creates nothing.
	def journey_empty_title() -> dict[str, Any]:
		before_count = len(_api_tasks(server))
		_open_candidate_nueva(page)
		page.locator('[data-testid="studio-task-title"]').fill("")
		page.locator('[data-testid="studio-task-save"]').click()
		page.wait_for_selector(".studio-task-error", timeout=10000)
		error_text = (page.locator(".studio-task-error").text_content() or "").strip()
		assert "título" in error_text, error_text
		assert page.locator('[data-testid="studio-task-panel"]').count() == 1
		after_count = len(_api_tasks(server))
		page.keyboard.press("Escape")
		close_panel()
		assert before_count == after_count, (before_count, after_count)
		return {"error_text": error_text, "api_count_before": before_count, "api_count_after": after_count}

	# Reserved tabs and the reserved proposal action name their tasks.
	def journey_reserved() -> dict[str, Any]:
		open_task("HOD-101")
		seen: dict[str, str] = {}
		for tab, testid in (("ejecución", "studio-slot-ejecucion"),
		                    ("conversación", "studio-slot-conversacion"),
		                    ("expediente", "studio-slot-expediente")):
			page.locator(f'[data-testid="studio-tab-{tab}"]').click()
			page.wait_for_selector(f'[data-testid="{testid}"]', timeout=10000)
			seen[testid] = (page.locator(f'[data-testid="{testid}"]').text_content() or "").strip()
		page.locator('[data-testid="studio-tab-relaciones"]').click()
		page.wait_for_selector('[data-testid="studio-slot-relaciones"]', timeout=10000)
		seen["studio-slot-relaciones"] = (page.locator('[data-testid="studio-slot-relaciones"]').text_content() or "").strip()
		seen["child_field_visible"] = str(page.locator('[data-testid="studio-child-title"]').count() == 1)
		page.locator('[data-testid="studio-tab-detalle"]').click()
		page.locator('[data-testid="studio-task-proposal"]').click()
		page.wait_for_timeout(400)
		notice = page.locator(".studio-task-slot").all_text_contents()
		seen["proposal_notice"] = " | ".join(t.strip() for t in notice)
		page.keyboard.press("Escape")
		close_panel()
		for ref in ("R9-08", "R9-10", "R9-11", "R9-09", "R9-20"):
			assert any(ref in text for text in seen.values()), f"{ref} not named in {seen}"
		return {"slots": seen}

	# Classic fallback: with Studio navigation off there is no sheet.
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
		studio_root = p2.locator('[data-studio-board="true"]').count()
		studio_panel = p2.locator('[data-testid="studio-task-panel"]').count()
		ctx2.close()
		assert studio_root == 0 and studio_panel == 0, (studio_root, studio_panel)
		return {"studio_root_count": studio_root, "studio_panel_count": studio_panel}

	record("crear_tarea_cli_mcp", journey_create_task)
	record("crear_subtarea_relaciones", journey_create_subtask)
	record("nota_bloqueo_en_tienda", journey_blocker_note)
	record("editar_campos_cli_mcp", journey_edit_fields)
	record("volver_scroll_foco", journey_back_scroll_focus)
	record("conflicto_sin_sobrescribir", journey_conflict)
	record("negativo_titulo_vacio", journey_empty_title)
	record("pestanas_reservadas_y_propuesta", journey_reserved)
	record("fallback_clasico", journey_classic_fallback)
	results["_page_errors"] = page_errors[:10]
	context.close()
	mcp.close()
	return results


def dependencies_dump(server: WsServer, binary: Path, project_dir: Path,
                      allocated: dict[str, str]) -> dict[str, Any]:
	"""Raw API + CLI dumps for the blocker-note exception evidence.

	Captured on the pristine run1 copy before any journey mutates it, so the
	receipt carries the measured ``dependencies`` of HOD-101 (cross-project
	dep ND-101), HOD-104 and its subtask HOD-104.1 (seed HOD-116, dep
	HOD-101 in store) instead of a hardcoded claim in the exception text.
	"""
	out: dict[str, Any] = {}
	for seed_key in ("HOD-101", "HOD-104", "HOD-116"):
		task_id = allocated[seed_key]
		with urllib.request.urlopen(
			server.address + f"/projects/hod/api/task/{task_id}", timeout=20
		) as resp:
			api_task = json.loads(resp.read().decode("utf-8"))
		out[seed_key] = {
			"allocated_id": task_id,
			"api": api_task,
			"cli": cli_task_view(binary, project_dir, task_id),
		}
	return out


def api_negatives(server: WsServer, binary: Path, project_dir: Path) -> dict[str, Any]:
	"""Direct API negatives without mutating seeds (bogus update revision)."""
	out: dict[str, Any] = {}

	def put(body: dict[str, Any]) -> dict[str, Any]:
		req = urllib.request.Request(
			server.address + "/projects/hod/api/tasks/HOD-101",
			data=json.dumps(body).encode("utf-8"),
			headers={"Content-Type": "application/json"},
			method="PUT",
		)
		try:
			with urllib.request.urlopen(req, timeout=20) as resp:
				return {"http_status": resp.status, "body": resp.read().decode("utf-8", "replace")[:600]}
		except urllib.error.HTTPError as exc:
			return {"http_status": exc.code, "body": exc.read().decode("utf-8", "replace")[:600]}

	stale = put({"title": "Titulo con revision obsoleta", "expectedRevision": "0" * 64})
	out["stale_revision_update"] = stale
	try:
		out["hod101_after"] = {"title": cli_task_view(binary, project_dir, "HOD-101").get("title")}
	except Exception as exc:  # noqa: BLE001
		out["hod101_after"] = {"error": str(exc)[:200]}
	return out


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-314" not in line]
	return "\n".join(lines)


EXCEPTIONS = [
	"Region entregada = la hoja ancha (R9-07). El rail es R9-02, la barra superior R9-03 y la superficie bajo el fondo R9-04; no se comparan.",
	"Pestanas reservadas: Ejecucion llega con R9-08, Conversacion con R9-10 y Expediente con R9-11 (slots nombrados, sin simular). Relaciones reserva dependencias, documentos y adjuntos para R9-09 y entrega solo la creacion de subtareas al guardar, exigida por AC2. El boton «Proponer cambio» queda reservado a R9-20: no existe endpoint de lista de propuestas en el producto y la semilla no importa propuestas; al pulsarlo, la hoja lo declara sin inventar datos.",
	"Nota de bloqueo ausente en HOD-101 (dato ausente, misma causa que la excepcion 4 de HDB-311), acotada a HOD-101 en los tres tamanos «detalle»: su dependencia cruzada ND-101 no esta importada en la tienda de la semilla. Volcado crudo persistido en dependencies_dump (API y CLI de HOD-101, HOD-104 y HOD-104.1 en la copia run1 pristina): HOD-101 dependencies=[] en ambos canales; HOD-104 dependencies=[] en ambos; HOD-104.1 (semilla HOD-116) dependencies=[HOD-101], el ejemplo en-tienda del recorrido. La nota no es un control interactivo sino un elemento informativo ausente que dispara pixeles, bordes y planos: la clausula AC5 «sin controles ausentes» no lo cubre como control y esta excepcion acota su coste medido a HOD-101 «detalle». Coste: texto de la nota (slice nota: 2062 px a 1440/1280 y 1380 px a 390), punto plano note_peach (delta 32 medido: [255,241,223] frente a [255,255,255]) y cascada exacta de −59 px (45 px de nota + 14 px de gap; desc_dy −59,0 medido en los tres tamanos) solo en descripcion/criterios y en el pie a 390 (dy −59,0 in-flow en los tres: pie static). A 1440 el pie NO sigue esa cascada: dy −7,27 px (830,891 candidato frente a 838,156 prototipo) y slice pie de 5676 px por desplazamiento sticky in-flow, no por la cascada de −59. Triangulacion medida: pie candidate sticky bottom 0; hueco in-flow tras criterios 59,844 px identico en candidato-1440, prototipo-390 y candidato-390; prototipo-1440 pegado a ras (stuck) con hueco 8,109 px; con la nota presente el pie in-flow del candidato quedaria en y=889,89 px y el sticky lo pegaria a y=838,15625 px = prototipo exacto. A 1280 el pie ya esta a dy=0 en ambos (pegado en ambos). Cierre: importar dependencias cruzadas en la semilla (HDB-308/R9-09).",	"Nombres de estado configurados «Pendiente/En curso/Terminada» (autoridad Rust) frente a los fijos del prototipo «Por hacer/En curso/Hecho»; AC3 prohibe perder estados configurados. Su coste son los glifos de la rejilla y de la tarjeta bajo el fondo.",
	"Pildora de revision: el producto no almacena un contador de revisiones; la hoja muestra «Revision <sha256[:8]>» con la huella real del fichero (campo revision de la API) frente al «Revision 1» del prototipo. Coste medido en la banda de titulo/meta.",
	"Fecha: el orden de segmentos del input date nativo sigue la locale del Chromium anfitrion (dd/mm/aaaa en este equipo) frente a mm/dd/yyyy y 01/08/2027 del kit; el valor subyacente 2027-01-08 coincide en ambos lados y el render local del prototipo en este Chromium produce los mismos angulos que el candidato. Coste medido en el slice de rejilla (control de fecha).",
	"Subtarea en creacion: el campo «Nueva subtarea» vive en Relaciones de una tarea ya guardada; al crear una tarea nueva no se acepta subtarea en el mismo guardado (AC2 se cumple con dos recorridos: crear tarea y crear subtarea desde la ficha).",
	"Pie en borradores y archivadas: en un borrador abierto el pie omite «Publicar tarea» (la promocion vive en la pagina clasica de Borradores) y en una tarea archivada de solo lectura el pie se reduce a Cerrar; Rust conserva la autoridad de esos cambios de estado.",
	"Lector de pantalla real: NOT_RUN (sin lector de pantalla en el entorno; queda la evidencia de foco, teclado y ARIA de los recorridos).",
]


def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB314 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB314 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB314 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb314-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-314",
		"alcance": "R9-07 marco de ficha Studio (hoja ancha, pestana Detalle entregada, restantes reservadas)",
		"metodo": {
			"regions": "sheet crop x=[W-980,W) desktop, x=[0,W) mobile, y=[0,H) (rail R9-02, topbar R9-03 and collection R9-04 excluded)",
			"bands": "cabecera/titulo/pestanas/campos/criterios/pie cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile",
			"flats": f"median RGB patches within +/-{FLAT_TOLERANCE} per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel in Playwright; every write re-read by CLI (task view --json) and MCP (task_view over stdio); conflict proved against a CLI parallel edit",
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
	deps_dump: dict[str, Any] = {}
	candidate_styles: dict[str, Any] = {}
	try:
		visual_rows, manifest = load_visual(kit_root)
		kit_check = verify_references(kit_root, manifest)
		manifest_doc = {
			"visual_rows": len(visual_rows),
			"unique_references": len(manifest),
			"r9_01_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-01"),
			"r9_02_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-02"),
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
		allocated = {r["seed_key"]: r.get("allocated_id") for r in id_map["tasks"]}
		detail_allocated = allocated.get(DETAIL_SEED_KEY)
		if not detail_allocated:
			integrity_failures.append(f"seed key {DETAIL_SEED_KEY} has no allocated id")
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
				run1_cases = capture_cases(browser, server1, kit_root, proto, runs_dir, "run1", detail_allocated)
				styles_ctx = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
				                                 timezone_id="Europe/Madrid", color_scheme="light")
				styles_ctx.add_init_script("try { localStorage.setItem('hodei.studioNavigation', 'on'); } catch (e) {}")
				spage = styles_ctx.new_page()
				spage.goto(server1.address + "/projects/hod/board")
				spage.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
				spage.wait_for_timeout(900)
				_open_candidate_detalle(spage, detail_allocated)
				candidate_styles = style_probe(spage, CANDIDATE_STYLE_SELECTORS)
				styles_ctx.close()
				project_dir1 = copy1 / id_map["projects"]["HOD"]["dir"]
				deps_dump = dependencies_dump(server1, Path(binary), project_dir1, allocated)
				journeys = run_journeys(browser, server1, Path(binary), project_dir1, allocated)
				negatives_api = api_negatives(server1, Path(binary), project_dir1)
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
				run2_cases = capture_cases(browser, server2, kit_root, proto, runs_dir, "run2", detail_allocated)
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
				"prototype_styles_detalle_1440": proto["styles_detalle_1440"],
				"candidate_styles_detalle_1440": candidate_styles,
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
		receipt["dependencies_dump"] = deps_dump
		receipt["negatives_api"] = negatives_api
		receipt["seed_cli"] = {"run1": {k: cli_run1.get(k) for k in ("checked", "mismatches") if k in cli_run1},
		                       "run2": {k: cli_run2.get(k) for k in ("checked", "mismatches") if k in cli_run2}}
		journey_failures = [name for name, entry in journeys.items()
		                    if name != "_page_errors" and entry.get("result") != "PASS"]
		if journey_failures:
			integrity_failures.append(f"journey failures: {journey_failures}")
		if journeys.get("_page_errors"):
			integrity_failures.append(f"page errors during journeys: {journeys['_page_errors']}")
		receipt["exceptions"] = EXCEPTIONS
		receipt["not_run"] = [
			"lector de pantalla real (sin SR en el entorno; evidencia de foco/teclado/ARIA en journeys)",
			"pestanas Ejecucion/Conversacion/Expediente y resto de Relaciones: reservadas por alcance (R9-08/R9-10/R9-11/R9-09), no implementadas",
			"propuestas: reservado a R9-20 (sin endpoint de lista; el boton declara el alcance)",
		]
		receipt["risks"] = [
			"El veredicto numerico de detalle supera el 1% en los tres tamanos por la nota de bloqueo ausente como dato (dependencia cruzada no importada por la semilla) y su cascada; la descomposicion por elemento esta persistida en element_slices. nueva cumple AC5 en los tres tamanos. La revision independiente debe aceptar o rechazar la excepcion acotada a detalle.",
			"El borrador por Escape vive en la pestana (mapa en memoria del componente): recargar la pagina lo pierde, como el buffer del prototipo en su pestana.",
			"La restauracion de scroll al volver se midio en escritorio; en movil el contenedor interior no desplaza (desplaza el marco Layout).",
		]
		product_pass = bool(
			counts_ok
			and detail_allocated
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run1_cases)
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2_cases)
			and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
			and not journey_failures
		)
		receipt["verdict"] = "PASS" if product_pass else "FAIL"
		receipt["verdict_detail"] = (
			"sheet regions within R9-07 tolerances and journeys pass"
			if product_pass else
			"sheet diverges from Studio or a journey failed; see visual cases, journeys and exceptions (detalle excess decomposed in element_slices: absent blocker note as absent cross-project dependency data with HDB-308 seed scope, configured status names, real revision hash pill, host date-input locale)"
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
		print(f"HDB314 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB314 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB314 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB314 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB314-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-314", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb314-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/detalle-1440.png"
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

		with tempfile.TemporaryDirectory(prefix="hdb314-region-") as tmp:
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
			ok_same = region_compare314(ref_p, same_p, (0, 0, 400, 200))
			ok_shift = region_compare314(ref_p, shifted_p, (0, 0, 400, 200))
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			proto_land = {"head": {"x": 20, "y": 20, "w": 40, "h": 20}, "title": None, "meta": None,
			              "tabs": None, "grid": [], "note": None, "desc": None, "crit_head": None,
			              "crit_rows": [], "foot": None}
			cand_land = {"head": {"x": 20, "y": 20, "w": 40, "h": 20}, "title": None, "meta": None,
			             "tabs": None, "grid": [], "note": None, "desc": None, "crit_head": None,
			             "crit_rows": [], "foot": None}
			ok_sliced = region_compare314(ref_p, sliced_p, (0, 0, 400, 200), None, proto_land, cand_land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-head", groups.get("cabecera", {}).get("pixels_over") == 800, str(groups.get("cabecera", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB314-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB314-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB314-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB314-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB314-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB314-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB314-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-07 task sheet harness and receipt (HDB-314).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB314_KIT", "/tmp/muse-r9-hdb314")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-314")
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



