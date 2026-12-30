#!/usr/bin/env python3
"""R9-08 execution tab harness and receipt (HDB-317).

Extends the R9-07 harness (``hdb317_receipt.py``), which extends R9-04
(``hdb311_receipt.py``), R9-02 (``hdb309_receipt.py``) and R9-01
(``hdb308_receipt.py``): the same kit reference verification, seed
builder and isolation discipline, plus the delivered Ejecución region
comparison (wide sheet with the Ejecución tab active: definition of
done, implementation plan, execution notes, final summary, fixed
footer), the edit journeys with disk + CLI + MCP readback field by
field, the empty-DoD negative (draft, focus and other tabs intact,
nothing written), the inherited 409 conflict proof and the remaining
reserved-tab checks.

Exit-code contract (no false successes), mirroring HDB-317:

- ``0`` — harness integrity holds (references verify, seed/CLI agrees,
  both capture runs agree, journeys executed, negatives detected). The
  product verdict lives in the receipt; ``--strict-product`` also exits
  ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered region (AC5 tolerances apply only inside it): the wide sheet
itself with Ejecución active — desktop ``x=[W-980,W)``, ``y=[0,H)``;
mobile ``x=[0,W)``, ``y=[0,H)``. The rail (R9-02), topbar (R9-03) and
the collection surface under the backdrop (R9-04) belong to earlier
tasks and are not compared.

Bands inside the region are diagnostic rows cut at DOM landmarks measured
on the prototype rendered locally in this same Chromium: cabecera /
titulo / pestanas / dod / plan / notas / resumen / pie. Every case
persists an element decomposition (``element_slices``): masked pixel
attribution over the rounded prototype DOM rects (header, title, meta,
tabs, DoD head and rows, plan, notes, summary, footer), reconciled
against the region total (sum + remainder).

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

STATES = ["ejecucion"]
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
	"""Diagnostic band rows cut at measured prototype Ejecucion landmark tops."""
	head = landmarks.get("head") or {}
	head_bottom = int(round(float(head["y"]) + float(head["h"]))) if head else 68
	tabs_top = _band_int(landmarks, "tabs", head_bottom + 120)
	dod_top = _band_int(landmarks, "dod_head", tabs_top + 60)
	plan_top = _band_int(landmarks, "plan_label", dod_top + 160)
	notes_top = _band_int(landmarks, "notes_label", plan_top + 120)
	summary_top = _band_int(landmarks, "summary_label", notes_top + 120)
	foot_top = _band_int(landmarks, "foot", height)
	return [
		("cabecera", 0, head_bottom),
		("titulo", head_bottom, tabs_top),
		("pestanas", tabs_top, dod_top),
		("dod", dod_top, plan_top),
		("plan", plan_top, notes_top),
		("notas", notes_top, summary_top),
		("resumen", summary_top, foot_top),
		("pie", foot_top, height),
	]


def flat_points(landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	pill = landmarks.get("meta_pill")
	if pill:
		points["pill_tint"] = (pill["x"] + 3.0, pill["y"] + pill["h"] / 2.0)
	tab = landmarks.get("tab_ejecucion")
	if tab:
		points["tab_on_tint"] = (tab["x"] + 3.0, tab["y"] + tab["h"] / 2.0)
	save = landmarks.get("save")
	if save:
		points["save_main"] = (save["x"] + 6.0, save["y"] + save["h"] / 2.0)
	head = landmarks.get("head")
	if head:
		points["head_paper"] = (head["x"] + head["w"] - 90.0, head["y"] + 8.0)
	# Points below the fold have no raster to sample in either image;
	# they are omitted instead of sampled empty.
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
		("dod", [proto.get("dod_head")] + list(proto.get("dod_rows") or []),
		 [cand.get("dod_head")] + list(cand.get("dod_rows") or [])),
		("plan", one(proto, "plan_label") + one(proto, "plan"),
		 one(cand, "plan_label") + one(cand, "plan")),
		("notas", one(proto, "notes_label") + one(proto, "notes"),
		 one(cand, "notes_label") + one(cand, "notes")),
		("resumen", one(proto, "summary_label") + one(proto, "summary"),
		 one(cand, "summary_label") + one(cand, "summary")),
		("archivos", one(proto, "archivos_label") + one(proto, "archivos"),
		 one(cand, "archivos_label") + one(cand, "archivos")),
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
	plan = proto.get("plan")
	cand_plan = cand.get("plan")
	region_total = int(diff.sum())
	return {
		"method": (
			"pixels with max RGB diff > threshold inside rounded prototype DOM "
			"rects clipped to the delivered region, attributed in order "
			"cabecera/titulo/meta/pestanas/dod/plan/notas/resumen/archivos/pie "
			"with a claimed mask"),
		"groups": out,
		"plan_dy_candidate_minus_prototype_px": (
			round(float(cand_plan["y"]) - float(plan["y"]), 2)
			if plan and cand_plan else None),
		"archivos_present_prototype": proto.get("archivos") is not None,
		"archivos_present_candidate": cand.get("archivos") is not None,
		"sum_pixels_over": total,
		"region_pixels_over": region_total,
		"remainder_pixels_over": region_total - total,
		"remainder_note": (
			"El resto no atribuido a rects del prototipo es inferencia causal (desplazamientos "
			"en huecos entre rects), no medicion del slicer; el slicer solo mide los grupos."),
	}


def region_compare317(reference: Path, candidate: Path, box: tuple[int, int, int, int],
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
  const body = document.querySelector('#tiBody');
  const fields = body ? Array.from(body.querySelectorAll('.field')) : [];
  const fieldByLabel = (prefix) => fields.find(f => (f.textContent || '').trim().startsWith(prefix)) || null;
  const planField = fieldByLabel('Plan de implementación');
  const notesField = fieldByLabel('Notas de ejecución');
  const summaryField = fieldByLabel('Resumen final');
  const archivosField = fieldByLabel('Archivos modificados');
  const dodList = body ? Array.from(body.querySelectorAll('.tiList')).find(l => (l.querySelector(':scope > .row')?.textContent || '').includes('Definición de terminado')) : null;
  const dodHead = dodList ? dodList.querySelector(':scope > .row') : null;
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
    tab_ejecucion: rect(tabs ? Array.from(tabs.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith('Ejecución')) : null),
    dod_head: rect(dodHead),
    dod_rows: dodList ? Array.from(dodList.querySelectorAll(':scope > .row')).filter(r => r.querySelector('input[type="checkbox"]')).map(r => rect(r)) : [],
    plan: rect(planField?.querySelector('textarea')),
    plan_label: rect(planField),
    notes: rect(notesField?.querySelector('textarea')),
    notes_label: rect(notesField),
    summary: rect(summaryField?.querySelector('textarea')),
    summary_label: rect(summaryField),
    archivos: rect(archivosField?.querySelector('textarea')),
    archivos_label: rect(archivosField),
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
  return {
    panel: rect(byId('studio-task-panel')),
    head: rect(document.querySelector('.studio-task-head')),
    title: rect(byId('studio-task-title')),
    meta: rect(document.querySelector('.studio-task-meta')),
    meta_pill: rect(document.querySelector('.studio-task-meta .studio-task-pill')),
    tabs: rect(document.querySelector('.studio-task-tabs')),
    tab_ejecucion: rect(byId('studio-tab-ejecución')),
    dod_head: rect(byId('studio-dod-count')?.closest('.studio-task-criteria-head')),
    dod_rows: Array.from(document.querySelectorAll('.studio-task-criteria-row')).map(r => rect(r)),
    plan: rect(byId('studio-task-plan')),
    plan_label: rect(byId('studio-task-plan')?.closest('label')),
    notes: rect(byId('studio-task-notes')),
    notes_label: rect(byId('studio-task-notes')?.closest('label')),
    summary: rect(byId('studio-task-summary')),
    summary_label: rect(byId('studio-task-summary')?.closest('label')),
    archivos: rect(byId('studio-task-modified-files')),
    archivos_label: rect(byId('studio-task-modified-files')?.closest('label')),
    foot: rect(document.querySelector('.studio-task-foot')),
    save: rect(byId('studio-task-save')),
    discard: rect(byId('studio-task-discard')),
  };
}
"""

CANDIDATE_STYLE_SELECTORS = {
	"title_input": '[data-testid="studio-task-title"]',
	"plan": '[data-testid="studio-task-plan"]',
	"notes": '[data-testid="studio-task-notes"]',
	"summary": '[data-testid="studio-task-summary"]',
	"tab_on": '[data-testid="studio-tab-ejecución"]',
	"save_main": '[data-testid="studio-task-save"]',
	"pill": ".studio-task-meta .studio-task-pill",
}

PROTOTYPE_STYLE_SELECTORS = {
	"title_input": "#tiTitle",
	"plan": "#tiBody textarea",
	"notes": "#tiBody textarea",
	"summary": "#tiBody textarea",
	"tab_on": "#tiTabs .on",
	"save_main": ".tiFoot .main",
	"pill": ".tiMeta .pill",
}


def edge_compare317(proto: dict[str, Any], cand: dict[str, Any], width: int) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in ("panel", "head", "title", "meta", "tabs", "tab_ejecucion", "dod_head",
	            "plan", "plan_label", "notes", "notes_label", "summary", "summary_label", "archivos", "archivos_label",
	            "foot", "save", "discard"):
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	proto_rows = proto.get("dod_rows") or []
	cand_rows = cand.get("dod_rows") or []
	for i in range(max(len(proto_rows), len(cand_rows))):
		p = proto_rows[i] if i < len(proto_rows) else None
		c = cand_rows[i] if i < len(cand_rows) else None
		d = _rect_delta(p, c)
		deltas[f"dod_row_{i}"] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


def _open_prototype_detalle(page: Any) -> None:
	page.locator(".taskcard .tasktitle").first.click(timeout=10000)
	page.wait_for_selector("#tiTitle", timeout=10000)
	page.wait_for_timeout(800)


def _open_prototype_ejecucion(page: Any) -> None:
	_open_prototype_detalle(page)
	page.locator('#tiTabs button', has_text="Ejecución").first.click(timeout=10000)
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
		_open_prototype_ejecucion(page)
		page.evaluate("document.fonts.ready")
		landmarks[f"ejecucion-{width}"] = page.evaluate(PROTO_LANDMARKS_JS)
		if width == 1440:
			styles = style_probe(page, PROTOTYPE_STYLE_SELECTORS)
		shot = outdir / f"ejecucion-{width}.png"
		page.screenshot(path=str(shot), animations="disabled")
		screenshots[f"ejecucion-{width}"] = shot
		page.close()
	same_rasterizer: dict[str, Any] = {}
	for key, shot in screenshots.items():
		state, width_s = key.rsplit("-", 1)
		width = int(width_s)
		height = 900 if width == 1440 else 720 if width == 1280 else 844
		box = region_box(width, height)
		reference = kit_root / "referencia" / "pantallas" / f"{key}.png"
		cmp_result = region_compare317(reference, shot, box)
		same_rasterizer[key] = {
			"pct_over_threshold": cmp_result.get("pct_over_threshold"),
			"pixels_over": cmp_result.get("pixels_over"),
			"region_pixels": cmp_result.get("region_pixels"),
		}
	return {"landmarks": landmarks, "screenshots": screenshots, "styles_ejecucion_1440": styles,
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


def _open_candidate_ejecucion(page: Any, allocated_id: str) -> None:
	_open_candidate_detalle(page, allocated_id)
	page.locator('[data-testid="studio-tab-ejecución"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-task-plan"]', timeout=10000)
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
		if key in ("title", "tabs", "tab_ejecucion", "save", "discard", "dod_head",
		           "plan", "notes", "summary")
		or key.startswith("dod_rows")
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
		"archivos_candidate_present": cand.get("archivos") is not None,
	}


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str, detail_allocated_id: str) -> list[dict[str, Any]]:
	"""Capture the three Visual.csv R9-08 cases (ejecucion x 3 sizes)."""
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
			_open_candidate_ejecucion(page, detail_allocated_id)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			cand_landmarks = page.evaluate(CANDIDATE_LANDMARKS_JS)
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(proto_landmarks, height)
			reference = kit_root / "referencia" / "pantallas" / f"{state}-{width}.png"
			box = region_box(width, height)
			pixels = region_compare317(reference, shot, box, bands, proto_landmarks, cand_landmarks)
			edges = edge_compare317(proto_landmarks, cand_landmarks, width)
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
			"clientInfo": {"name": "hdb317-receipt", "version": "1"},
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


def _dod_texts(task: dict[str, Any]) -> tuple[list[str], list[bool]]:
	texts: list[str] = []
	checked: list[bool] = []
	items = task.get("definitionOfDone") or []
	for item in items:
		if isinstance(item, dict):
			texts.append(str(item.get("text") or ""))
			checked.append(bool(item.get("checked")))
		else:
			texts.append(str(item))
			checked.append(False)
	return texts, checked


def _changed_keys(before: dict[str, Any], after: dict[str, Any]) -> list[str]:
	volatile = {"updatedAt"}
	keys = set(before) | set(after)
	return sorted(k for k in keys if k not in volatile and before.get(k) != after.get(k))


def run_journeys(browser: Any, server: WsServer, binary: Path, project_dir: Path,
                 allocated: dict[str, str]) -> dict[str, Any]:
	"""Real AC2/AC3 journeys over the Ejecucion tab, with disk, CLI and MCP readback."""
	results: dict[str, Any] = {}
	mcp = McpClient(binary, project_dir)

	def cli_view(task_id: str) -> dict[str, Any]:
		return cli_task_view(binary, project_dir, task_id)

	def disk_state(task_id: str) -> dict[str, Any]:
		cli = cli_view(task_id)
		path = Path(str(cli.get("path") or ""))
		if not path.is_file():
			tasks_dir = project_dir / "backlog" / "tasks"
			candidates = [p for p in tasks_dir.glob("*.md") if f"id: {task_id}" in p.read_text(encoding="utf-8", errors="replace")]
			assert len(candidates) == 1, f"disk file for {task_id}: {candidates}"
			path = candidates[0]
		raw = path.read_bytes()
		return {"path": str(path), "sha256": hashlib.sha256(raw).hexdigest(),
		        "bytes": len(raw), "text": raw.decode("utf-8", "replace")}

	def record(name: str, fn: Any) -> None:
		try:
			detail = fn() or {}
			results[name] = {"result": "PASS", "detail": detail}
		except Exception as exc:  # noqa: BLE001
			results[name] = {"result": "FAIL", "detail": {"error": f"{type(exc).__name__}: {str(exc)[:400]}"}}
		finally:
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

	def open_ejecucion(seed_key: str) -> str:
		task_id = open_task(seed_key)
		page.locator('[data-testid="studio-tab-ejecución"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-task-plan"]', timeout=10000)
		page.wait_for_timeout(500)
		return task_id

	def close_panel() -> None:
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=15000)
		page.wait_for_timeout(500)

	# AC1/AC2: edit plan, DoD, notes and summary in Ejecucion; switch tabs without
	# losing the draft; save and prove on disk + CLI that only edited fields changed.
	def journey_edit_ejecucion() -> dict[str, Any]:
		task_id = allocated["HOD-101"]
		before_cli = cli_view(task_id)
		before_disk = disk_state(task_id)
		original_plan = str(before_cli.get("implementationPlan") or "")
		original_desc = str(before_cli.get("description") or "")
		orig_dod_texts, _ = _dod_texts(before_cli)
		assert orig_dod_texts == ["Pruebas reproducibles", "Revisión independiente"], orig_dod_texts
		open_ejecucion("HOD-101")
		assert page.locator('[data-testid="studio-task-plan"]').input_value() == original_plan
		assert page.locator('[data-testid="studio-dod-input-0"]').input_value() == "Pruebas reproducibles"
		assert page.locator('[data-testid="studio-task-notes"]').input_value() == str(before_cli.get("implementationNotes") or "")
		assert page.locator('[data-testid="studio-task-summary"]').input_value() == str(before_cli.get("finalSummary") or "")
		new_plan = original_plan + " Paso anadido desde la ficha en R9-08."
		page.locator('[data-testid="studio-task-plan"]').fill(new_plan)
		new_dod0 = "Pruebas reproducibles y pase E2E"
		page.locator('[data-testid="studio-dod-input-0"]').fill(new_dod0)
		if not page.locator('[data-testid="studio-dod-check-1"]').is_checked():
			page.locator('[data-testid="studio-dod-check-1"]').check()
		page.locator('[data-testid="studio-dod-add"]').click()
		page.wait_for_selector('[data-testid="studio-dod-input-2"]', timeout=10000)
		new_dod2 = "DoD anadido desde Ejecucion"
		page.locator('[data-testid="studio-dod-input-2"]').fill(new_dod2)
		new_notes = "Notas de ejecucion escritas desde la ficha R9-08."
		new_summary = "Resumen final escrito desde la ficha R9-08."
		page.locator('[data-testid="studio-task-notes"]').fill(new_notes)
		page.locator('[data-testid="studio-task-summary"]').fill(new_summary)
		original_modified = list(before_cli.get("modifiedFiles") or [])
		new_modified_line = "crates/hodei-boards/src/execution_tab.rs"
		page.locator('[data-testid="studio-task-modified-files"]').fill("\n".join(original_modified + [new_modified_line]))
		# Alternate tabs: Detalle and Relaciones must not lose the Ejecucion draft.
		page.locator('[data-testid="studio-tab-detalle"]').click()
		page.wait_for_selector('[data-testid="studio-task-description"]', timeout=10000)
		assert page.locator('[data-testid="studio-task-description"]').input_value() == original_desc
		page.locator('[data-testid="studio-tab-relaciones"]').click()
		page.wait_for_selector('[data-testid="studio-slot-relaciones"]', timeout=10000)
		page.locator('[data-testid="studio-tab-ejecución"]').click()
		page.wait_for_selector('[data-testid="studio-task-plan"]', timeout=10000)
		assert page.locator('[data-testid="studio-task-plan"]').input_value() == new_plan
		assert page.locator('[data-testid="studio-task-notes"]').input_value() == new_notes
		assert page.locator('[data-testid="studio-task-summary"]').input_value() == new_summary
		assert page.locator('[data-testid="studio-dod-input-0"]').input_value() == new_dod0
		assert page.locator('[data-testid="studio-dod-input-2"]').input_value() == new_dod2
		assert page.locator('[data-testid="studio-dod-check-1"]').is_checked()
		assert page.locator('[data-testid="studio-task-modified-files"]').input_value() == "\n".join(original_modified + [new_modified_line])
		page.locator('[data-testid="studio-task-save"]').click()
		close_panel()
		after_cli = cli_view(task_id)
		after_disk = disk_state(task_id)
		assert after_cli.get("implementationPlan") == new_plan, after_cli.get("implementationPlan")
		assert after_cli.get("implementationNotes") == new_notes, after_cli.get("implementationNotes")
		assert after_cli.get("finalSummary") == new_summary, after_cli.get("finalSummary")
		after_dod_texts, after_dod_checked = _dod_texts(after_cli)
		# The shipped DoD payload diffs by text (edit = remove + add), so the
		# edited item is re-appended; assert the resulting set and checked map.
		assert set(after_dod_texts) == {new_dod0, "Revisión independiente", new_dod2}, after_dod_texts
		checked_by_text = dict(zip(after_dod_texts, after_dod_checked))
		assert checked_by_text["Revisión independiente"] is True, checked_by_text
		changed = _changed_keys(before_cli, after_cli)
		assert after_cli.get("modifiedFiles") == original_modified + [new_modified_line], after_cli.get("modifiedFiles")
		allowed = {"implementationPlan", "implementationNotes", "finalSummary", "definitionOfDone", "modifiedFiles"}
		assert set(changed) <= allowed, f"unexpected changed CLI keys: {changed}"
		assert allowed <= set(changed), f"edited keys missing from diff: {changed}"
		assert "Paso anadido desde la ficha en R9-08" in after_disk["text"]
		assert "title: Validar el destino de cada propuesta" in after_disk["text"]
		assert original_desc[:60] in after_disk["text"]
		assert after_disk["sha256"] != before_disk["sha256"]
		mcp_text = mcp.task_view_text(task_id)
		mcp_contains = {probe: (probe in mcp_text) for probe in (new_plan, new_notes, new_summary, new_dod0, new_dod2)}
		assert all(mcp_contains.values()), mcp_contains
		return {"task_id": task_id, "disk_before_sha256": before_disk["sha256"],
		        "disk_after_sha256": after_disk["sha256"], "disk_path": after_disk["path"],
		        "cli_changed_keys": changed,
		        "cli_after": {"implementationPlan": after_cli.get("implementationPlan"),
		                      "implementationNotes": after_cli.get("implementationNotes"),
		                      "finalSummary": after_cli.get("finalSummary"),
		                      "definitionOfDone": after_cli.get("definitionOfDone")},
		        "mcp_contains": mcp_contains}

	# AC3 negative: an empty DoD item blocks the save; typed text, focus and the
	# other tabs stay intact and nothing is written to disk.
	def journey_empty_dod_negative() -> dict[str, Any]:
		task_id = allocated["HOD-102"]
		before_cli = cli_view(task_id)
		before_disk = disk_state(task_id)
		original_desc = str(before_cli.get("description") or "")
		open_ejecucion("HOD-102")
		page.locator('[data-testid="studio-dod-add"]').click()
		page.wait_for_selector('[data-testid="studio-dod-input-2"]', timeout=10000)
		draft_plan = "Plan que no debe guardarse hasta completar el DoD."
		page.locator('[data-testid="studio-task-plan"]').fill(draft_plan)
		page.locator('[data-testid="studio-task-save"]').click()
		page.wait_for_selector(".studio-task-error", timeout=15000)
		page.wait_for_timeout(700)
		error_text = (page.locator(".studio-task-error").text_content() or "").strip()
		assert "definición de terminado vacío" in error_text, error_text
		active = _active_identity(page)
		assert active.get("testid") == "studio-dod-input-2", active
		assert page.locator('[data-testid="studio-task-panel"]').count() == 1
		assert page.locator('[data-testid="studio-task-plan"]').input_value() == draft_plan
		# The rest of the sheet is intact: Detalle keeps its values, back keeps the draft.
		page.locator('[data-testid="studio-tab-detalle"]').click()
		page.wait_for_selector('[data-testid="studio-task-description"]', timeout=10000)
		desc_in_detalle = page.locator('[data-testid="studio-task-description"]').input_value()
		assert desc_in_detalle == original_desc, desc_in_detalle[:80]
		page.locator('[data-testid="studio-tab-ejecución"]').click()
		page.wait_for_selector('[data-testid="studio-task-plan"]', timeout=10000)
		assert page.locator('[data-testid="studio-task-plan"]').input_value() == draft_plan
		assert page.locator('[data-testid="studio-dod-input-2"]').input_value() == ""
		mid_disk = disk_state(task_id)
		assert mid_disk["sha256"] == before_disk["sha256"], "disk changed after failed validation"
		mid_cli = cli_view(task_id)
		assert mid_cli.get("implementationPlan") == before_cli.get("implementationPlan")
		assert _dod_texts(mid_cli) == _dod_texts(before_cli)
		# Recovery: completing the item lets the same draft save.
		page.locator('[data-testid="studio-dod-input-2"]').fill("DoD completado tras el error")
		page.locator('[data-testid="studio-task-save"]').click()
		close_panel()
		after_cli = cli_view(task_id)
		assert after_cli.get("implementationPlan") == draft_plan, after_cli.get("implementationPlan")
		after_texts, _ = _dod_texts(after_cli)
		assert "DoD completado tras el error" in after_texts, after_texts
		return {"task_id": task_id, "error_text": error_text, "active_after_error": active,
		        "disk_sha_before": before_disk["sha256"], "disk_sha_after_error": mid_disk["sha256"],
		        "description_intact_in_detalle": desc_in_detalle == original_desc,
		        "saved_plan_after_recovery": after_cli.get("implementationPlan"),
		        "saved_dod_texts_after_recovery": after_texts}

	# Inherited 409: a parallel CLI edit while the Ejecucion draft is open must
	# not be overwritten; the draft survives Escape and discard restores the CLI state.
	def journey_conflict() -> dict[str, Any]:
		task_id = allocated["HOD-103"]
		before_cli = cli_view(task_id)
		original_plan = str(before_cli.get("implementationPlan") or "")
		open_ejecucion("HOD-103")
		draft_plan = "Plan en conflicto R9-08 sin sobrescribir."
		page.locator('[data-testid="studio-task-plan"]').fill(draft_plan)
		proc = subprocess.run([str(binary), "task", "edit", task_id, "--title", "Titulo cambiado por CLI en conflicto"],
		                      cwd=str(project_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
		                      text=True, timeout=60)
		assert proc.returncode == 0, (proc.stdout + proc.stderr)[:300]
		page.locator('[data-testid="studio-task-save"]').click()
		page.wait_for_selector(".studio-task-conflict", timeout=15000)
		conflict_text = (page.locator(".studio-task-conflict").text_content() or "").strip()
		assert "La versión guardada cambió" in conflict_text, conflict_text
		assert page.locator('[data-testid="studio-task-plan"]').input_value() == draft_plan
		cli_mid = cli_view(task_id)
		assert cli_mid.get("title") == "Titulo cambiado por CLI en conflicto", cli_mid.get("title")
		assert str(cli_mid.get("implementationPlan") or "") == original_plan, cli_mid.get("implementationPlan")
		page.keyboard.press("Escape")
		close_panel()
		open_task("HOD-103")
		try:
			page.wait_for_selector('[data-testid="studio-task-plan"]', timeout=3000)
		except Exception:
			page.locator('[data-testid="studio-tab-ejecución"]').click(timeout=10000)
			page.wait_for_selector('[data-testid="studio-task-plan"]', timeout=10000)
		restored_plan = page.locator('[data-testid="studio-task-plan"]').input_value()
		assert restored_plan == draft_plan, f"draft not restored after Escape: {restored_plan!r}"
		page.locator('[data-testid="studio-task-discard"]').click()
		page.get_by_role("button", name="Discard changes").click(timeout=10000)
		close_panel()
		active = _active_identity(page)
		assert "studio-board-tasktitle" in (active.get("className") or ""), active
		open_ejecucion("HOD-103")
		after_discard_plan = page.locator('[data-testid="studio-task-plan"]').input_value()
		assert after_discard_plan == original_plan, after_discard_plan
		page.keyboard.press("Escape")
		close_panel()
		return {"task_id": task_id, "conflict_text": conflict_text,
		        "cli_plan_unchanged_by_draft": str(cli_mid.get("implementationPlan") or "") == original_plan,
		        "draft_restored_after_escape": restored_plan == draft_plan,
		        "plan_after_discard": after_discard_plan,
		        "active_after_discard": active}

	# Remaining reserved tabs still name their tasks; Ejecucion is delivered.
	def journey_reserved() -> dict[str, Any]:
		open_ejecucion("HOD-101")
		seen: dict[str, str] = {}
		seen["ejecucion_plan_visible"] = str(page.locator('[data-testid="studio-task-plan"]').count() == 1)
		for tab, testid in (("conversación", "studio-slot-conversacion"),
		                    ("expediente", "studio-slot-expediente")):
			page.locator(f'[data-testid="studio-tab-{tab}"]').click()
			page.wait_for_selector(f'[data-testid="{testid}"]', timeout=10000)
			seen[testid] = (page.locator(f'[data-testid="{testid}"]').text_content() or "").strip()
		page.locator('[data-testid="studio-tab-relaciones"]').click()
		page.wait_for_selector('[data-testid="studio-slot-relaciones"]', timeout=10000)
		seen["studio-slot-relaciones"] = (page.locator('[data-testid="studio-slot-relaciones"]').text_content() or "").strip()
		seen["child_field_visible"] = str(page.locator('[data-testid="studio-child-title"]').count() == 1)
		page.keyboard.press("Escape")
		close_panel()
		for ref in ("R9-10", "R9-11", "R9-09"):
			assert any(ref in text for text in seen.values()), f"{ref} not named in {seen}"
		assert page.locator('[data-testid="studio-slot-ejecucion"]').count() == 0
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

	record("editar_ejecucion_guardar_disco_cli_mcp", journey_edit_ejecucion)
	record("negativo_dod_vacio_ac3", journey_empty_dod_negative)
	record("conflicto_ejecucion_409", journey_conflict)
	record("pestanas_reservadas_restantes", journey_reserved)
	record("fallback_clasico", journey_classic_fallback)
	results["_page_errors"] = page_errors[:10]
	context.close()
	mcp.close()
	return results


def ejecucion_dump(server: WsServer, binary: Path, project_dir: Path,
                   allocated: dict[str, str]) -> dict[str, Any]:
	"""Raw API + CLI dump of HOD-101 execution fields on the pristine run1 copy.

	Captured before any journey mutates the copy, so the receipt carries the
	measured plan / DoD / notes / summary / modifiedFiles the Ejecucion tab
	renders, instead of a hardcoded claim in the exception text.
	"""
	task_id = allocated["HOD-101"]
	with urllib.request.urlopen(
		server.address + f"/projects/hod/api/task/{task_id}", timeout=20
	) as resp:
		api_task = json.loads(resp.read().decode("utf-8"))
	cli = cli_task_view(binary, project_dir, task_id)
	fields = ("id", "title", "implementationPlan", "implementationNotes",
	          "finalSummary", "definitionOfDone", "acceptanceCriteria", "modifiedFiles")
	return {
		"allocated_id": task_id,
		"api": {k: api_task.get(k) for k in fields if k in api_task},
		"cli": {k: cli.get(k) for k in fields if k in cli},
	}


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
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-317" not in line]
	return "\n".join(lines)


EXCEPTIONS = [
	"Region entregada = la hoja ancha con la pestana Ejecucion activa (R9-08). El rail es R9-02, la barra superior R9-03 y la superficie bajo el fondo R9-04; no se comparan. Dentro de la hoja, las pestanas Conversacion (R9-10) y Expediente (R9-11) siguen siendo slots nombrados y Relaciones reserva dependencias, documentos y adjuntos para R9-09: al pulsarlos, la hoja declara su alcance sin simular datos. El boton «Proponer cambio» queda reservado a R9-20 como en HDB-314.",
	"Pildora de revision (misma excepcion que HDB-314): el producto no almacena un contador de revisiones; la hoja muestra «Revision <sha256[:8]>» con la huella real del fichero frente al «Revision 1» del prototipo. Coste medido en el slice meta.",
	"Nombres de estado configurados «Pendiente/En curso/Terminada» (autoridad Rust) frente a los fijos del prototipo «Por hacer/En curso/Hecho» en la tarjeta bajo el fondo; AC3 de HDB-314 prohibe perder estados configurados. Sin coste dentro de la region Ejecucion salvo el fondo oculto tras el backdrop.",
	"Lector de pantalla real: NOT_RUN (sin lector de pantalla en el entorno; queda la evidencia de foco, teclado y ARIA de los recorridos).",
]


def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB317 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB317 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB317 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb317-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-317",
		"alcance": "R9-08 pestana Ejecucion de la ficha Studio (definicion de terminado, plan, notas y resumen editables sobre el mismo motor de guardado de HDB-314)",
		"metodo": {
			"regions": "sheet crop x=[W-980,W) desktop, x=[0,W) mobile, y=[0,H) with the Ejecucion tab active (rail R9-02, topbar R9-03 and collection R9-04 excluded)",
			"bands": "cabecera/titulo/pestanas/dod/plan/notas/resumen/pie cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile",
			"flats": f"median RGB patches within +/-{FLAT_TOLERANCE} per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel in Playwright; every write re-read on disk (task file sha256 + raw text), by CLI (task view --json field by field) and MCP (task_view over stdio); empty-DoD negative proves nothing is written; 409 conflict proved against a CLI parallel edit",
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
			"r9_08_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-08"),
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
				_open_candidate_ejecucion(spage, detail_allocated)
				candidate_styles = style_probe(spage, CANDIDATE_STYLE_SELECTORS)
				styles_ctx.close()
				project_dir1 = copy1 / id_map["projects"]["HOD"]["dir"]
				deps_dump = ejecucion_dump(server1, Path(binary), project_dir1, allocated)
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
				"prototype_styles_ejecucion_1440": proto["styles_ejecucion_1440"],
				"candidate_styles_ejecucion_1440": candidate_styles,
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
		if not all(d["ok"] for d in determinism) or len(determinism) != 3:
			integrity_failures.append(f"run1/run2 determinism diverged: {determinism}")
		receipt["visual"]["determinism"] = determinism
		receipt["visual"]["element_slices_run1"] = {
			f'{case["state"]}-{case["width"]}': case.get("element_slices")
			for case in run1_cases
		}
		receipt["journeys"] = journeys
		receipt["ejecucion_dump"] = deps_dump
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
			"pestanas Conversacion/Expediente y resto de Relaciones: reservadas por alcance (R9-10/R9-11/R9-09), no implementadas; Ejecucion ya no es slot",
			"propuestas: reservado a R9-20 (sin endpoint de lista; el boton declara el alcance)",
		]
		receipt["risks"] = [
			"El veredicto numerico se lee junto a element_slices: cualquier exceso sobre el 1% queda descompuesto por elemento (grupo + resto reconciliado) y las excepciones acotan su causa medida (dato del prototipo frente a presentacion). La revision independiente debe aceptar o rechazar cada excepcion.",
			"El borrador por Escape vive en la pestana (mapa en memoria del componente): recargar la pagina lo pierde, como el buffer del prototipo en su pestana.",
			"La validacion de DoD vacio espeja la de criterios de Detalle (misma regla del guardado Studio): un DoD vacio ya no se descarta en silencio al guardar desde Ejecucion.",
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
			"sheet regions within R9-08 tolerances and journeys pass"
			if product_pass else
			"sheet diverges from Studio or a journey failed; see visual cases, journeys and exceptions (excess decomposed in element_slices; revision hash pill, below-fold modified-files field)"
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
		print(f"HDB317 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB317 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB317 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB317 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB317-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-317", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb317-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/ejecucion-1440.png"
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

		with tempfile.TemporaryDirectory(prefix="hdb317-region-") as tmp:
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
			ok_same = region_compare317(ref_p, same_p, (0, 0, 400, 200))
			ok_shift = region_compare317(ref_p, shifted_p, (0, 0, 400, 200))
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			empty_land = {"head": {"x": 20, "y": 20, "w": 40, "h": 20}, "title": None, "meta": None,
			              "tabs": None, "dod_head": None, "dod_rows": [], "plan": None, "plan_label": None,
			              "notes": None, "notes_label": None, "summary": None, "summary_label": None,
			              "archivos": None, "foot": None}
			proto_land = dict(empty_land)
			cand_land = dict(empty_land)
			ok_sliced = region_compare317(ref_p, sliced_p, (0, 0, 400, 200), None, proto_land, cand_land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-head", groups.get("cabecera", {}).get("pixels_over") == 800, str(groups.get("cabecera", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB317-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB317-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB317-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB317-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB317-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB317-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB317-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-07 task sheet harness and receipt (HDB-317).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB317_KIT", "/tmp/muse-r9-hdb317")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-317")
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



