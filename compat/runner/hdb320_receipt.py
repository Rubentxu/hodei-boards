#!/usr/bin/env python3
#!/usr/bin/env python3
"""R9-11 expediente tab harness and receipt (HDB-320).

Extends the R9-07/R9-10 harness family (``hdb319_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the delivered Expediente region — the wide
sheet with the Expediente tab active over HOD-101 (saved version,
pending checks, open questions, evidences, documents and executions
as the prototype's ``dossier()`` draws them). Journeys link a declared
support to a criterion and an authorized custody file from the sheet,
accept the criterion, export the evidence document and re-read every
record by CLI; negatives prove that an acceptance from an older task
revision no longer counts (and that a really-executed support derives
``stale-revision`` under a freshness demand), that a vanished artifact
offers recovery without exposing server paths, and that artifacts
outside the authorized perimeter never resolve as available.

Exit-code contract (no false successes), mirroring HDB-319:

- ``0`` — harness integrity holds (references verify, seed/CLI agrees,
  both capture runs agree, journeys executed, negatives detected). The
  product verdict lives in the receipt; ``--strict-product`` also exits
  ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered region (AC5 tolerances apply only inside it): the wide sheet
itself with Expediente active — desktop ``x=[W-980,W)``, ``y=[0,H)``;
mobile ``x=[0,W)``, ``y=[0,H)``.

Bands and element slices inside the region derive from DOM landmarks
measured on the prototype rendered locally in this same Chromium;
slice attribution reconciles exactly against the region total
(sum + remainder) for every case.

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
from hdb309_receipt import WsServer, inter_woff2_fingerprint, served_inter_fingerprint  # noqa: E402
from hdb311_receipt import _pixel_box, _rect_delta, flat_compare  # noqa: E402
from hdb317_receipt import McpClient, _active_identity, _changed_keys  # noqa: E402

STATES = ["expediente"]
DETAIL_SEED_KEY = "HOD-101"
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
PANEL_WIDTH = 980
RAIL_WIDTH = 234


def region_box(state: str, width: int, height: int) -> tuple[int, int, int, int]:
	"""Delivered region (x0, y0, x1, y1) for a state at a viewport size."""
	if width <= 390:
		return (0, 0, width, height)
	return (width - PANEL_WIDTH, 0, width, height)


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
	head_bottom = _rect_bottom(landmarks.get("head"), 68)
	tabs_top = _band_int(landmarks, "tabs", head_bottom + 120)
	version_top = _band_int(landmarks, "version", tabs_top + 40)
	box_top = _band_int(landmarks, "box", version_top + 40)
	verificar_top = _band_int(landmarks, "verificar_titulo", box_top + 140)
	preguntas_top = _band_int(landmarks, "preguntas_titulo", verificar_top + 80)
	evidencias_top = _band_int(landmarks, "evidencias_titulo", preguntas_top + 40)
	docs_top = _band_int(landmarks, "docs_titulo", evidencias_top + 40)
	foot_top = _band_int(landmarks, "foot", height)
	return [
		("cabecera", 0, head_bottom),
		("titulo", head_bottom, tabs_top),
		("pestanas", tabs_top, version_top),
		("version", version_top, box_top),
		("caja", box_top, verificar_top),
		("verificar", verificar_top, preguntas_top),
		("preguntas", preguntas_top, evidencias_top),
		("evidencias", evidencias_top, docs_top),
		("documentos", docs_top, foot_top),
		("pie", foot_top, height),
	]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	pill = landmarks.get("meta_pill")
	if pill:
		points["pill_tint"] = (pill["x"] + 3.0, pill["y"] + pill["h"] / 2.0)
	tab = landmarks.get("tab_expediente")
	if tab:
		points["tab_on_tint"] = (tab["x"] + 3.0, tab["y"] + tab["h"] / 2.0)
	save = landmarks.get("save")
	if save:
		points["save_main"] = (save["x"] + 6.0, save["y"] + save["h"] / 2.0)
	head = landmarks.get("head")
	if head:
		points["head_paper"] = (head["x"] + head["w"] - 90.0, head["y"] + 8.0)
	box = landmarks.get("box")
	if box:
		points["box_paper"] = (box["x"] + 6.0, box["y"] + 6.0)
	note = landmarks.get("impedimentos")
	if note:
		points["note_peach"] = (note["x"] + 6.0, note["y"] + note["h"] / 2.0)
	# Points below the fold have no raster to sample in either image;
	# they are omitted instead of sampled empty.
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
	groups = [
		("cabecera", _one(proto, "head"), _one(cand, "head")),
		("titulo", _one(proto, "title"), _one(cand, "title")),
		("meta", _one(proto, "meta"), _one(cand, "meta")),
		("pestanas", _one(proto, "tabs"), _one(cand, "tabs")),
		("version", _one(proto, "version"), _one(cand, "version")),
		("exportar", _one(proto, "export_btn"), _one(cand, "export_btn")),
		("titulo_caja", _one(proto, "box_title"), _one(cand, "box_title")),
		("impedimentos", _one(proto, "impedimentos"), _one(cand, "impedimentos")),
		("reserva", _one(proto, "reserva"), _one(cand, "reserva")),
		("gestionar", _one(proto, "gestionar"), _one(cand, "gestionar")),
		("caja", _one(proto, "box"), _one(cand, "box")),
		("verificar_titulo", _one(proto, "verificar_titulo"), _one(cand, "verificar_titulo")),
		("verificar_item", _one(proto, "verificar_item"), _one(cand, "verificar_item")),
		("preguntas_titulo", _one(proto, "preguntas_titulo"), _one(cand, "preguntas_titulo")),
		("evidencias_titulo", _one(proto, "evidencias_titulo"), _one(cand, "evidencias_titulo")),
		("documentos_titulo", _one(proto, "docs_titulo"), _one(cand, "docs_titulo")),
		("ejecuciones_titulo", _one(proto, "ejecuciones_titulo"), _one(cand, "ejecuciones_titulo")),
		("pie", _one(proto, "foot"), _one(cand, "foot")),
	]
	return [(name, [r for r in rects if r], [r for r in cand_rects if r]) for name, rects, cand_rects in groups]


def element_slice_counts(diff: Any, box: tuple[int, int, int, int], state: str,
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
			"en huecos entre rects), no medicion del slicer; el slicer solo mide los grupos."),
	}


def region_compare320(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str = "expediente",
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


EXPEDIENTE_EDGE_KEYS = (
	"panel", "head", "title", "meta", "tabs", "tab_expediente", "export_btn", "box",
	"reserva", "gestionar", "verificar_titulo", "preguntas_titulo", "evidencias_titulo",
	"docs_titulo", "foot", "save", "discard",
)




def edge_compare320(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


PROTO_EXPEDIENTE_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const body = document.querySelector('#tiBody');
  const strongs = body ? Array.from(body.querySelectorAll('strong')) : [];
  const spans = body ? Array.from(body.querySelectorAll('span')) : [];
  const buttons = body ? Array.from(body.querySelectorAll('button')) : [];
  const box = body ? body.querySelector('.box.tiList') : null;
  const boxSpans = box ? Array.from(box.querySelectorAll('span')) : [];
  const foot = document.querySelector('.tiFoot');
  const tabs = document.querySelector('#tiTabs');
  const footBtn = (t) => foot ? Array.from(foot.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith(t)) : null;
  return {
    panel: rect(document.querySelector('#panel')),
    head: rect(document.querySelector('#modalhead')),
    title: rect(document.querySelector('#tiTitle')),
    meta: rect(document.querySelector('.tiMeta')),
    meta_pill: rect(document.querySelector('.tiMeta .pill')),
    tabs: rect(tabs),
    tab_expediente: rect(tabs ? Array.from(tabs.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith('Expediente')) : null),
    version: rect(strongs.find(s => (s.textContent || '').trim().startsWith('Versión guardada')) || null),
    export_btn: rect(buttons.find(b => (b.textContent || '').includes('Exportar JSON')) || null),
    box: rect(box),
    box_title: rect(box ? box.querySelector('b') : null),
    impedimentos: rect(box ? box.querySelector('.orange') : null),
    reserva: rect(boxSpans.find(s => (s.textContent || '').trim().startsWith('Reserva')) || null),
    gestionar: rect(box ? Array.from(box.querySelectorAll('button')).find(b => (b.textContent || '').includes('Gestionar')) || null : null),
    verificar_titulo: rect(strongs.find(s => (s.textContent || '').trim().startsWith('Por verificar')) || null),
    verificar_item: rect(spans.find(s => (s.textContent || '').trim().startsWith('○')) || null),
    preguntas_titulo: rect(strongs.find(s => (s.textContent || '').trim().startsWith('Preguntas abiertas')) || null),
    evidencias_titulo: rect(strongs.find(s => (s.textContent || '').trim().startsWith('Evidencias ·')) || null),
    docs_titulo: rect(strongs.find(s => (s.textContent || '').trim().startsWith('Documentos y decisiones')) || null),
    ejecuciones_titulo: rect(strongs.find(s => (s.textContent || '').trim().startsWith('Ejecuciones ·')) || null),
    foot: rect(foot),
    save: rect(foot ? foot.querySelector('.main') : null),
    discard: rect(footBtn('Descartar')),
  };
}
"""

CAND_EXPEDIENTE_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const panel = byId('studio-task-panel');
  const box = byId('studio-expediente-box');
  return {
    panel: rect(panel),
    head: rect(panel ? panel.querySelector('.studio-task-head') : null),
    title: rect(byId('studio-task-title')),
    meta: rect(panel ? panel.querySelector('.studio-task-meta') : null),
    meta_pill: rect(panel ? panel.querySelector('.studio-task-meta .studio-task-pill') : null),
    tabs: rect(panel ? panel.querySelector('.studio-task-tabs') : null),
    tab_expediente: rect(byId('studio-tab-expediente')),
    version: rect(byId('studio-expediente-version')),
    export_btn: rect(byId('studio-expediente-export')),
    box: rect(box),
    box_title: rect(box ? box.querySelector('b') : null),
    impedimentos: rect(box ? box.querySelector('.studio-task-note') : null),
    reserva: rect(byId('studio-expediente-reserva')),
    gestionar: rect(byId('studio-expediente-manage')),
    verificar_titulo: rect(byId('studio-expediente-pending-title')),
    verificar_item: rect(byId('studio-expediente-pending-0')),
    preguntas_titulo: rect(byId('studio-expediente-questions-title')),
    evidencias_titulo: rect(byId('studio-expediente-evidence-title')),
    docs_titulo: rect(byId('studio-expediente-docs-title')),
    ejecuciones_titulo: rect(byId('studio-expediente-executions-title')),
    foot: rect(panel ? panel.querySelector('.studio-task-foot') : null),
    save: rect(byId('studio-task-save')),
    discard: rect(byId('studio-task-discard')),
  };
}
"""


def _proto_open_expediente(page: Any) -> None:
	page.locator(".taskcard .tasktitle").first.click(timeout=10000)
	page.wait_for_selector("#tiTitle", timeout=10000)
	page.locator('#tiTabs button', has_text="Expediente").first.click(timeout=10000)
	page.wait_for_selector("#tiBody .box", timeout=10000)
	page.wait_for_timeout(800)


def _reference_path(kit_root: Path, state: str, width: int) -> Path:
	return kit_root / "referencia" / "pantallas" / f"{state}-{width}.png"


def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
	"""Render the kit prototype states locally: landmarks and raster check."""
	html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
	outdir = workdir / "proto-local"
	outdir.mkdir(parents=True, exist_ok=True)
	landmarks: dict[str, Any] = {}
	screenshots: dict[str, Path] = {}
	openers = {
		"expediente": (_proto_open_expediente, PROTO_EXPEDIENTE_LANDMARKS_JS),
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
		cmp_result = region_compare320(reference, shot, box, state)
		same_rasterizer[key] = {
			"pct_over_threshold": cmp_result.get("pct_over_threshold"),
			"pixels_over": cmp_result.get("pixels_over"),
			"region_pixels": cmp_result.get("region_pixels"),
		}
	return {"landmarks": landmarks, "screenshots": screenshots, "same_rasterizer": same_rasterizer}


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


def _open_candidate_expediente(page: Any, allocated_id: str) -> None:
	_open_candidate_detalle(page, allocated_id)
	page.locator('[data-testid="studio-tab-expediente"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-expediente-evidence-title"]', timeout=15000)
	page.wait_for_timeout(900)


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
	interactive = {"title", "tabs", "tab_expediente", "export_btn", "gestionar", "save", "discard"}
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
                  runs_dir: Path, run_label: str, allocated: dict[str, str]) -> list[dict[str, Any]]:
	"""Capture the three Visual.csv R9-11 cases (expediente x 3 sizes)."""
	cases: list[dict[str, Any]] = []
	outdir = runs_dir / run_label
	outdir.mkdir(parents=True, exist_ok=True)
	detail_id = allocated[DETAIL_SEED_KEY]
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
			page.goto(server.address + "/projects/hod/board")
			page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
			page.wait_for_timeout(1100)
			_open_candidate_expediente(page, detail_id)
			page.wait_for_function("() => (document.querySelector('[data-testid=\"studio-expediente-box\"] .studio-task-note')?.textContent || '').includes('Espera a ND-101')", timeout=15000)
			page.wait_for_timeout(400)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			cand_landmarks = page.evaluate(CAND_EXPEDIENTE_LANDMARKS_JS)
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(state, proto_landmarks, height)
			reference = _reference_path(kit_root, state, width)
			box = region_box(state, width, height)
			pixels = region_compare320(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
			edge_keys = EXPEDIENTE_EDGE_KEYS if width > 390 else tuple(
				k for k in EXPEDIENTE_EDGE_KEYS if k not in ("foot", "save", "discard"))
			edges = edge_compare320(proto_landmarks, cand_landmarks, width, edge_keys)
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


CRITERION_1 = "Confirmar el resultado al reabrir"
CRITERION_2 = "Comprobar el caso de error"
METHOD_101 = "Recorrido manual con captura R9-11"
NOTE_101 = "Nota del recorrido R9-11"
ATTACH_101 = "prueba-expediente.txt"
ATTACH_CONTENT = "Evidencia R9-11: salida de pruebas del recorrido.\n"
METHOD_MISSING = "Evidencia con archivo que luego falta R9-11"
ATTACH_MISSING = "prueba-ausente.txt"
RUN_METHOD = "Soporte ejecutado por CLI R9-11"


def _cli_json(binary: Path, project_dir: Path, args: list[str]) -> dict[str, Any]:
	proc = subprocess.run(
		[str(binary), *args],
		cwd=str(project_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
		text=True, check=False, timeout=120,
	)
	if proc.returncode != 0:
		raise RuntimeError(f"{' '.join(args)} failed rc={proc.returncode}: {(proc.stdout + proc.stderr)[:400]}")
	return json.loads(proc.stdout[proc.stdout.index("{"):])


def _evidence_report(binary: Path, project_dir: Path, task_id: str, freshness: bool = False) -> dict[str, Any]:
	args = ["task", "evidence", "list", task_id, "--json"]
	if freshness:
		args.append("--require-freshness")
	return _cli_json(binary, project_dir, args)


def _evidence_records(report: dict[str, Any]) -> dict[str, dict[str, Any]]:
	out: dict[str, dict[str, Any]] = {}
	for group in list(report.get("criteria") or []) + list(report.get("historical") or []):
		for support in group.get("supports") or []:
			record = support["record"]
			out[record["id"]] = {"record": record, "derivedState": support.get("derivedState"),
			                    "confirmation": None, "group": group}
		for acceptance in group.get("acceptances") or []:
			record = acceptance["record"]
			out[record["id"]] = {"record": record, "derivedState": None,
			                    "confirmation": acceptance.get("confirmation"), "group": group}
		for kind in ("claims", "evaluations"):
			for record in group.get(kind) or []:
				out[record["id"]] = {"record": record, "derivedState": None,
				                    "confirmation": None, "group": group}
	return out


def _current_revision(binary: Path, project_dir: Path, task_id: str) -> str:
	return str(_evidence_report(binary, project_dir, task_id).get("taskRevision") or "")


def _evidence_store_sha(project_dir: Path, task_id: str) -> str | None:
	path = project_dir / "backlog" / ".evidence" / f"{task_id}.json"
	return hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None


def _seed_cross_project_dep(server: WsServer, allocated: dict[str, str]) -> dict[str, Any]:
	"""Add the HOD-101 -> ND-101 dep the shared seed builder drops.

	The pinned semilla gives HOD-101 a dependency on the NextDraw task
	ND-101, but the single-project seed writes ``dependencies: []``
	(measured). The prototype dossier shows that wait as its impediment
	note, so the harness completes the edge through the same owning-
	project PUT the Relaciones tab uses (HDB-318), after the CLI/seed
	comparison and before capture, in both run copies.
	"""
	task_id = allocated[DETAIL_SEED_KEY]
	dep_id = allocated.get("ND-task-101") or "ND-101"
	with urllib.request.urlopen(
		server.address + f"/projects/hod/api/task/{task_id}", timeout=20
	) as resp:
		before = json.loads(resp.read().decode("utf-8"))
	body: dict[str, Any] = {"dependencies": [dep_id]}
	revision = before.get("revision")
	if isinstance(revision, str) and revision:
		body["expectedRevision"] = revision
	req = urllib.request.Request(
		server.address + f"/projects/hod/api/tasks/{task_id}",
		data=json.dumps(body).encode("utf-8"),
		headers={"Content-Type": "application/json"}, method="PUT")
	try:
		with urllib.request.urlopen(req, timeout=20) as resp:
			status = resp.status
			resp.read()
	except urllib.error.HTTPError as exc:
		raise RuntimeError(f"seed dep PUT failed: {exc.code} {exc.read().decode('utf-8', 'replace')[:300]}")
	with urllib.request.urlopen(
		server.address + f"/projects/hod/api/task/{task_id}", timeout=20
	) as resp:
		after = json.loads(resp.read().decode("utf-8"))
	deps_after = list(after.get("dependencies") or [])
	assert status == 200 and dep_id in deps_after, {"status": status, "deps_after": deps_after}
	return {"http_status": status, "task_id": task_id, "dependency": dep_id,
	        "dependencies_before": list(before.get("dependencies") or []),
	        "dependencies_after": deps_after,
	        "revision_before_present": bool(revision)}


def _cli_edit_description(binary: Path, project_dir: Path, task_id: str, text: str) -> None:
	proc = subprocess.run(
		[str(binary), "task", "edit", task_id, "--description", text],
		cwd=str(project_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
		text=True, check=False, timeout=120,
	)
	if proc.returncode != 0:
		raise RuntimeError(f"task edit {task_id} failed rc={proc.returncode}: {(proc.stdout + proc.stderr)[:400]}")


def _tree_snapshot(project_dir: Path) -> dict[str, str]:
	root = project_dir / "backlog"
	out: dict[str, str] = {}
	if not root.is_dir():
		return out
	for path in sorted(root.rglob("*")):
		if not path.is_file():
			continue
		rel = path.relative_to(project_dir).as_posix()
		if rel.endswith(".lock") or "/cache/" in rel or rel.startswith("backlog/."):
			continue
		out[rel] = hashlib.sha256(path.read_bytes()).hexdigest()
	return out


def run_journeys(browser: Any, server: WsServer, binary: Path, project_dir: Path,
                 allocated: dict[str, str]) -> dict[str, Any]:
	"""Real R9-11 journeys over the Expediente tab and its contracts."""
	results: dict[str, Any] = {}
	state: dict[str, Any] = {}

	def cli_view(task_id: str) -> dict[str, Any]:
		return cli_task_view(binary, project_dir, task_id)

	def disk_state(task_id: str) -> dict[str, Any]:
		cli = cli_view(task_id)
		path = Path(str(cli.get("path") or ""))
		if not path.is_file():
			path = project_dir / str(cli.get("path") or "")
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
	context.add_init_script(
		"try { localStorage.setItem('hodei.studioNavigation', 'on'); "
		"localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
	)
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

	def goto_board() -> None:
		page.goto(server.address + "/projects/hod/board")
		page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
		page.wait_for_timeout(900)

	def open_expediente(seed_key: str) -> str:
		task_id = allocated[seed_key]
		_open_candidate_expediente(page, task_id)
		page.wait_for_timeout(600)
		return task_id

	def open_manage(seed_key: str) -> str:
		task_id = open_expediente(seed_key)
		page.locator('[data-testid="studio-expediente-manage"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-expediente-manage-area"]', timeout=10000)
		page.wait_for_timeout(400)
		return task_id

	def close_panel() -> None:
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=15000)
		page.wait_for_timeout(500)

	def wait_notice(prefix: str) -> str:
		for _ in range(40):
			loc = page.locator('[data-testid="studio-expediente-notice"]')
			if loc.count() == 1:
				text = (loc.text_content() or "").strip()
				if prefix in text:
					return text
			page.wait_for_timeout(500)
			now = page.locator('[data-testid="studio-expediente-notice"]')
			seen = (now.text_content() or "").strip() if now.count() == 1 else ""
			err = page.locator('[data-testid="studio-expediente-error"]')
			seen_err = (err.text_content() or "").strip() if err.count() == 1 else ""
		raise AssertionError(f"notice {prefix!r} never appeared; notice={seen!r} error={seen_err!r}")

	# AC1+AC2: link a declared support to criterion 1 and an authorized
	# custody file, accept the criterion, export from the sheet and
	# re-read ids and revision by CLI; only the new attachment (setup)
	# and the evidence store file may change on disk.
	def journey_vincular() -> dict[str, Any]:
		task_id = allocated["HOD-101"]
		locator = f"backlog/attachments/{task_id}/{ATTACH_101}"
		before_tree = _tree_snapshot(project_dir)
		att_path = project_dir / "backlog" / "attachments" / task_id / ATTACH_101
		att_path.parent.mkdir(parents=True, exist_ok=True)
		att_path.write_text(ATTACH_CONTENT, encoding="utf-8")
		att_rel = f"backlog/attachments/{task_id}/{ATTACH_101}"
		store_before = _evidence_store_sha(project_dir, task_id)
		task_before = disk_state(task_id)
		rev_before = _current_revision(binary, project_dir, task_id)
		assert rev_before, "no current task revision from CLI evidence list"
		rep0 = _evidence_records(_evidence_report(binary, project_dir, task_id, freshness=True))
		assert rep0 == {}, rep0
		open_expediente("HOD-101")
		assert page.locator('[data-testid="studio-slot-expediente"]').count() == 0
		panel_text = page.locator('[data-testid="studio-task-panel"]').inner_text()
		for probe in ("Evidencias · 0", "Por verificar · 4", "Preguntas abiertas · 0", "Documentos y decisiones · 2"):
			assert probe in panel_text, f"{probe!r} missing: {panel_text[:500]}"
		page.locator('[data-testid="studio-expediente-manage"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-expediente-manage-area"]', timeout=10000)
		page.wait_for_timeout(400)
		options = page.locator('[data-testid="studio-expediente-artifact"]').evaluate(
			"el => Array.from(el.options).map(o => o.value)")
		assert locator in options, options
		page.locator('[data-testid="studio-expediente-criterion"]').select_option("1")
		page.locator('[data-testid="studio-expediente-method"]').fill(METHOD_101)
		page.locator('[data-testid="studio-expediente-note"]').fill(NOTE_101)
		page.locator('[data-testid="studio-expediente-artifact"]').select_option(locator)
		page.locator('[data-testid="studio-expediente-add"]').click(timeout=10000)
		notice = wait_notice("Evidencia añadida:")
		support_id = notice.rsplit(":", 1)[1].strip()
		rep = _evidence_report(binary, project_dir, task_id, freshness=True)
		recs = _evidence_records(rep)
		assert support_id in recs, sorted(recs)
		record = recs[support_id]["record"]
		assert record.get("criterionText") == CRITERION_1, record
		assert record.get("artifacts") == [locator], record
		assert record.get("taskRevision") == rev_before, (record.get("taskRevision"), rev_before)
		assert recs[support_id]["derivedState"] == "available", recs[support_id]
		assert record.get("producer") == "Ilargia", record
		assert disk_state(task_id)["sha256"] == task_before["sha256"]
		store_after_add = _evidence_store_sha(project_dir, task_id)
		assert store_after_add and store_after_add != store_before
		support_text = page.locator(f'[data-testid="studio-expediente-support-{support_id}"]').inner_text()
		assert "Disponible" in support_text, support_text
		page.locator('[data-testid="studio-expediente-accept-1"]').click(timeout=10000)
		notice_acc = wait_notice("Criterio 1 aceptado:")
		acceptance_id = notice_acc.rsplit(":", 1)[1].strip()
		rep2 = _evidence_report(binary, project_dir, task_id, freshness=True)
		recs2 = _evidence_records(rep2)
		assert acceptance_id in recs2, sorted(recs2)
		acc = recs2[acceptance_id]["record"]
		assert acc.get("kind") == "acceptance", acc
		assert acc.get("taskRevision") == rev_before, acc
		assert acc.get("criterionText") == CRITERION_1, acc
		assert "Ilargia" in json.dumps(acc.get("acceptor"), ensure_ascii=False), acc.get("acceptor")
		row_text = page.locator(f'[data-testid="studio-expediente-evidence-{support_id}"]').inner_text()
		assert "Aceptada" in row_text, row_text
		manage_text = page.locator('[data-testid="studio-expediente-manage-area"]').inner_text()
		assert "Criterio aceptado en la revisión actual." in manage_text, manage_text[:600]
		ui_export = project_dir.parent / "ui-expediente-export.json"
		with page.expect_download(timeout=15000) as dl_info:
			page.locator('[data-testid="studio-expediente-export"]').click(timeout=10000)
		download = dl_info.value
		assert download.suggested_filename == f"{task_id}-expediente.json", download.suggested_filename
		download.save_as(str(ui_export))
		cli_export = project_dir.parent / "cli-expediente-export.json"
		proc = subprocess.run(
			[str(binary), "task", "evidence", "export", task_id, "--out", str(cli_export)],
			cwd=str(project_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
			text=True, timeout=60)
		assert proc.returncode == 0, (proc.stdout + proc.stderr)[:400]
		ui_doc = json.loads(ui_export.read_text(encoding="utf-8"))
		cli_doc = json.loads(cli_export.read_text(encoding="utf-8"))
		assert ui_doc.get("taskId") == cli_doc.get("taskId") == task_id, (ui_doc.get("taskId"), cli_doc.get("taskId"))
		assert ui_doc.get("schemaVersion") == cli_doc.get("schemaVersion"), (ui_doc.get("schemaVersion"), cli_doc.get("schemaVersion"))
		assert ui_doc.get("records") == cli_doc.get("records"), "browser export records differ from CLI export records"
		exported_ids = {r.get("id") for r in ui_doc.get("records") or []}
		assert {support_id, acceptance_id} <= exported_ids, exported_ids
		after_tree = _tree_snapshot(project_dir)
		changed = sorted(k for k in set(before_tree) | set(after_tree) if before_tree.get(k) != after_tree.get(k))
		assert changed == [att_rel], changed
		state.update({"task_id": task_id, "support_id": support_id, "acceptance_id": acceptance_id,
		              "locator": locator, "rev_before": rev_before})
		page.keyboard.press("Escape")
		close_panel()
		return {"task_id": task_id, "support_id": support_id, "acceptance_id": acceptance_id,
		        "criterion_text": record.get("criterionText"), "artifact_locator": locator,
		        "derived_state_cli": recs[support_id]["derivedState"],
		        "task_revision_cli": rev_before,
		        "record_task_revision_eq_current": record.get("taskRevision") == rev_before,
		        "acceptance_task_revision_eq_current": acc.get("taskRevision") == rev_before,
		        "task_file_sha_unchanged_by_evidence": disk_state(task_id)["sha256"] == task_before["sha256"],
		        "evidence_store_sha_before": store_before, "evidence_store_sha_after_add": store_after_add,
		        "disk_changed_vs_before_setup": changed,
		        "export_filename": download.suggested_filename,
		        "export_records_match_cli": ui_doc.get("records") == cli_doc.get("records"),
		        "export_record_count": len(ui_doc.get("records") or [])}

	# AC3 half 1: after the task revision advances, the accepted evidence
	# no longer counts (UI shows Revisar vigencia); a really-executed
	# support derives stale-revision under the freshness demand.
	def journey_obsoleta() -> dict[str, Any]:
		task_id = state["task_id"]
		support_id = state["support_id"]
		acceptance_id = state["acceptance_id"]
		locator = state["locator"]
		rev0 = state["rev_before"]
		desc0 = str(cli_view(task_id).get("description") or "")
		_cli_edit_description(binary, project_dir, task_id,
		                        desc0.rstrip() + " Revisión R9-11 para dejar obsoleta la evidencia.")
		rev1 = _current_revision(binary, project_dir, task_id)
		assert rev1 != rev0, (rev0, rev1)
		rep = _evidence_report(binary, project_dir, task_id, freshness=True)
		recs = _evidence_records(rep)
		assert recs[support_id]["record"].get("taskRevision") == rev0, recs[support_id]
		assert recs[acceptance_id]["record"].get("taskRevision") == rev0, recs[acceptance_id]
		run_record = _cli_json(binary, project_dir, [
			"task", "evidence", "add", task_id, "--criterion", "1",
			"--producer", "Runner R9-11", "--method", RUN_METHOD,
			"--run", "true", "--artifact", locator, "--json"])
		run_id = str(run_record.get("id") or "")
		assert run_id, run_record
		rep_fresh = _evidence_report(binary, project_dir, task_id, freshness=True)
		assert _evidence_records(rep_fresh)[run_id]["derivedState"] == "verified", _evidence_records(rep_fresh)[run_id]
		desc1 = str(cli_view(task_id).get("description") or "")
		_cli_edit_description(binary, project_dir, task_id,
		                        desc1.rstrip() + " Segunda revisión R9-11.")
		rev2 = _current_revision(binary, project_dir, task_id)
		assert rev2 != rev1
		rep_stale = _evidence_report(binary, project_dir, task_id, freshness=True)
		recs_stale = _evidence_records(rep_stale)
		assert recs_stale[run_id]["derivedState"] == "stale-revision", recs_stale[run_id]
		goto_board()
		open_manage("HOD-101")
		row_text = page.locator(f'[data-testid="studio-expediente-evidence-{support_id}"]').inner_text()
		assert "Revisar vigencia" in row_text, row_text
		acc_text = page.locator(f'[data-testid="studio-expediente-acceptance-{acceptance_id}"]').inner_text()
		assert "no cuenta como aceptada" in acc_text, acc_text
		assert page.locator('[data-testid="studio-expediente-accept-1"]').count() == 1
		page.keyboard.press("Escape")
		close_panel()
		return {"task_id": task_id, "support_id": support_id, "acceptance_id": acceptance_id,
		        "run_support_id": run_id,
		        "rev_before": rev0, "rev_after_first_edit": rev1, "rev_after_second_edit": rev2,
		        "run_support_derived_before_bump": "verified",
		        "run_support_derived_after_bump_cli": recs_stale[run_id]["derivedState"],
		        "declared_support_record_revision": recs[support_id]["record"].get("taskRevision"),
		        "ui_row_state_text": row_text.strip(),
		        "ui_acceptance_line": acc_text.strip(),
		        "ui_accept_button_present_again": True}

	# AC3 half 2: a vanished artifact derives not-available and the sheet
	# offers recovery (recheck / re-link) showing only the relative
	# locator — never an absolute server path.
	def journey_ausente() -> dict[str, Any]:
		task_id = allocated["HOD-101"]
		locator2 = f"backlog/attachments/{task_id}/{ATTACH_MISSING}"
		att2 = project_dir / "backlog" / "attachments" / task_id / ATTACH_MISSING
		att2.parent.mkdir(parents=True, exist_ok=True)
		att2.write_text(ATTACH_CONTENT, encoding="utf-8")
		open_manage("HOD-101")
		page.locator('[data-testid="studio-expediente-criterion"]').select_option("2")
		page.locator('[data-testid="studio-expediente-method"]').fill(METHOD_MISSING)
		page.locator('[data-testid="studio-expediente-artifact"]').select_option(locator2)
		page.locator('[data-testid="studio-expediente-add"]').click(timeout=10000)
		notice = wait_notice("Evidencia añadida:")
		missing_id = notice.rsplit(":", 1)[1].strip()
		rep = _evidence_report(binary, project_dir, task_id, freshness=True)
		assert _evidence_records(rep)[missing_id]["derivedState"] == "available"
		att2.unlink()
		page.keyboard.press("Escape")
		close_panel()
		open_manage("HOD-101")
		page.wait_for_selector(f'[data-testid="studio-expediente-missing-{missing_id}"]', timeout=15000)
		panel_text = page.locator('[data-testid="studio-task-panel"]').inner_text()
		assert "Archivo no encontrado" in panel_text, panel_text[:800]
		assert locator2 in panel_text, panel_text[:800]
		project_absent = str(project_dir) not in panel_text
		tmp_absent = "/tmp/" not in panel_text
		assert project_absent and tmp_absent, panel_text[:800]
		rep_missing = _evidence_report(binary, project_dir, task_id, freshness=True)
		derived_missing = _evidence_records(rep_missing)[missing_id]["derivedState"]
		assert derived_missing == "not-available", derived_missing
		att2.write_text(ATTACH_CONTENT, encoding="utf-8")
		page.locator(f'[data-testid="studio-expediente-recheck-{missing_id}"]').click(timeout=10000)
		page.wait_for_selector(f'[data-testid="studio-expediente-missing-{missing_id}"]',
		                       state="detached", timeout=15000)
		page.wait_for_timeout(600)
		support_text = page.locator(f'[data-testid="studio-expediente-support-{missing_id}"]').inner_text()
		assert "Disponible" in support_text and "no encontrado" not in support_text, support_text
		rep_back = _evidence_report(binary, project_dir, task_id, freshness=True)
		derived_back = _evidence_records(rep_back)[missing_id]["derivedState"]
		assert derived_back == "available", derived_back
		page.keyboard.press("Escape")
		close_panel()
		return {"task_id": task_id, "record_id": missing_id, "locator": locator2,
		        "derived_state_before_delete": "available",
		        "derived_state_missing_cli": derived_missing,
		        "derived_state_after_recheck_cli": derived_back,
		        "ui_project_abs_path_absent": bool(project_absent),
		        "ui_tmp_path_absent": bool(tmp_absent),
		        "recovery_by_recheck_restores_available": True}

	# Classic fallback: with Studio navigation off there is no sheet and
	# no Expediente tab at all.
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

	record("vincular_aceptar_exportar", journey_vincular)
	record("negativo_revision_obsoleta", journey_obsoleta)
	record("negativo_archivo_ausente", journey_ausente)
	record("fallback_clasico", journey_classic_fallback)
	results["_page_errors"] = page_errors[:10]
	context.close()
	return results


def expediente_dump(server: WsServer, binary: Path, project_dir: Path,
                    allocated: dict[str, str]) -> dict[str, Any]:
	"""Raw API + CLI dump of the seeded expediente state (pristine copy).

	Captured before any journey mutates the copy, so the receipt carries
	the measured empty evidence report and classified references the
	Expediente tab renders on the seeded HOD-101.
	"""
	out: dict[str, Any] = {}
	for seed_key in (DETAIL_SEED_KEY,):
		task_id = allocated[seed_key]
		with urllib.request.urlopen(
			server.address + f"/projects/hod/api/task/{task_id}", timeout=20
		) as resp:
			api_task = json.loads(resp.read().decode("utf-8"))
		with urllib.request.urlopen(
			server.address + f"/projects/hod/api/work/tasks/{task_id}/references", timeout=20
		) as resp:
			api_refs = json.loads(resp.read().decode("utf-8"))
		cli = cli_task_view(binary, project_dir, task_id)
		report = _evidence_report(binary, project_dir, task_id, freshness=True)
		fields = ("id", "title", "status", "assignee", "acceptanceCriteria",
		          "definitionOfDone", "references", "documentation", "questions")
		out[seed_key] = {
			"allocated_id": task_id,
			"api": {k: api_task.get(k) for k in fields if k in api_task},
			"cli": {k: cli.get(k) for k in fields if k in cli},
			"evidence_report_cli": report,
			"references_api": api_refs,
		}
	return out


def api_negatives(server: WsServer, binary: Path, project_dir: Path,
                  allocated: dict[str, str]) -> dict[str, Any]:
	"""Direct API negatives after the journeys (HOD-101 with evidence).

	- Adding evidence or accepting with a stale expected task revision
	  answers 409 and records nothing.
	- Accepting without an explicit acceptor answers 400.
	- An artifact locator outside the authorized perimeter (absolute
	  path, or one escaping the project root) is stored verbatim by the
	  declared-support contract but never resolves: the freshness
	  report derives not-available and the task file never changes.
	  Measured exactly as the server behaves; the UI picker only ever
	  offers authorized files, and file opening stays confined.
	- GET evidence/export returns the CLI export records byte-for-byte
	  as parsed documents (exportedAt excluded from the comparison).
	"""
	out: dict[str, Any] = {}
	checks: dict[str, bool] = {}
	task_id = allocated[DETAIL_SEED_KEY]

	def task_file_sha() -> str:
		cli = cli_task_view(binary, project_dir, task_id)
		path = Path(str(cli.get("path") or ""))
		if not path.is_file():
			path = project_dir / str(cli.get("path") or "")
		return hashlib.sha256(path.read_bytes()).hexdigest()

	def call(method: str, path: str, body: dict[str, Any] | None = None) -> dict[str, Any]:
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

	sha_before = task_file_sha()
	base = f"/projects/hod/api/tasks/{task_id}"
	stale_add = call("POST", base + "/evidence", {
		"criterionIndex": 1, "producer": "Runner R9-11",
		"method": "Negativo: soporte con revision obsoleta R9-11",
		"knowledgeClass": "declared", "result": "pass",
		"expectedTaskRevision": "0" * 64,
	})
	out["stale_expected_add"] = stale_add
	checks["stale_add_409"] = stale_add["http_status"] == 409

	no_actor = call("POST", base + "/evidence/accept", {
		"criterionIndex": 1, "method": "Negativo sin aceptante R9-11",
	})
	out["accept_without_actor"] = no_actor
	checks["accept_without_actor_400"] = no_actor["http_status"] == 400

	def outside(marker: str, locator: str, key: str) -> None:
		res = call("POST", base + "/evidence", {
			"criterionIndex": 1, "producer": "Runner R9-11", "method": marker,
			"knowledgeClass": "declared", "result": "pass", "artifacts": [locator],
		})
		rep = _evidence_report(binary, project_dir, task_id, freshness=True)
		recs = _evidence_records(rep)
		found = [entry for entry in recs.values() if entry["record"].get("method") == marker]
		derived = found[0]["derivedState"] if found else None
		out[key] = {"http_status": res["http_status"], "body": res["body"][:300],
		            "stored": bool(found), "derived_state_cli": derived}
		if res["http_status"] == 200:
			checks[f"{key}_stored_but_unavailable"] = bool(found) and derived == "not-available"
		else:
			checks[f"{key}_stored_but_unavailable"] = (res["http_status"] >= 400) and not found

	outside("Negativo fuera de perimetro absoluto R9-11", "/etc/passwd", "outside_absolute")
	outside("Negativo fuera de perimetro traversal R9-11", "../fuera-del-proyecto-r9-11.txt", "outside_traversal")

	export_api = call("GET", base + "/evidence/export")
	out["export_get_status"] = export_api["http_status"]
	cli_export_path = project_dir.parent / "api-negatives-export.json"
	proc = subprocess.run(
		[str(binary), "task", "evidence", "export", task_id, "--out", str(cli_export_path)],
		cwd=str(project_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
		text=True, timeout=60)
	checks["cli_export_rc0"] = proc.returncode == 0
	cli_doc = json.loads(cli_export_path.read_text(encoding="utf-8")) if cli_export_path.is_file() else {}
	api_doc = export_api.get("json") or {}
	checks["export_get_matches_cli_records"] = (
		export_api["http_status"] == 200
		and api_doc.get("taskId") == cli_doc.get("taskId") == task_id
		and api_doc.get("records") == cli_doc.get("records")
	)
	out["export_record_count"] = len(cli_doc.get("records") or [])
	sha_after = task_file_sha()
	checks["task_file_unchanged_by_negatives"] = sha_after == sha_before
	out["checks"] = checks
	return out


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-320" not in line]
	return "\n".join(lines)


EXCEPTIONS = [
	"Regiones entregadas = la hoja con Expediente activa (expediente, R9-11). El rail es R9-02 y queda fuera. La seccion Propuestas del prototipo se omite: no existe endpoint de lista (reservado a R9-20, como el slot de Expediente en HDB-319) y en la semilla su conteo es cero; queda bajo el pie fijo en los tres tamanos.",
	"Version y pildora de revision (misma excepcion que HDB-314/317/319): el producto no almacena un contador de revisiones; la hoja muestra la huella real del fichero (sha256[:8]) frente al «r1»/«Revision 1» del prototipo, tanto en la pildora meta como en «Version guardada». Coste medido en los slices meta y version; los rects meta_pill y version no forman parte de edge_deltas, asi que la afirmacion de bordes no los cubre.",
	"Vocabulario de estado (dato, no presentacion): la semilla usa el vocabulario Studio del producto («Pendiente») frente al «Por hacer» del prototipo; coste medido en el slice caja. Dos hechos de la copia de laboratorio, declarados: (1) la semilla compartida escribe dependencies: [] para la arista entre proyectos HOD-101 -> ND-101 (medido en disco), asi que el arnes la completa por el PUT del proyecto propietario tras el cotejo CLI y antes de capturar, en ambas copias (seed.cross_project_dep_completion); sin ese paso la copia no representa la semilla del prototipo. (2) El impedimento de la caja coincide literalmente («Espera a ND-101») porque el Expediente lo deriva de las dependencias guardadas contra el corpus del workspace ya cargado para Relaciones (parche 0073), mientras la pestana Detalle conserva su puerta de readiness entregada, donde una dependencia de otro proyecto se lee como ausente y no se muestra. Misma dependencia, dos superficies; se declara la divergencia interna en vez de ocultarla.",
	"Etiquetas de documentos y decisiones: el candidato muestra los identificadores reales de la copia («<id> · <titulo>» con la numeracion asignada por Rust) frente a las claves del prototipo (HOD-DOC-/HOD-ADR-). Los botones quedan bajo el pie fijo fuera de la region visible en los tres tamanos (fuera de region declarado en el inventario de controles), sin coste en la region entregada.",
	"«Aceptada» en la fila de evidencia significa aceptacion registrada contra la revision vigente de la tarea (record.taskRevision == revision actual del informe); la confirmacion canonica del contrato (recibo canonico) se muestra en la gestion como «Registrada, pendiente de confirmacion canonica» y nunca se inventa. Una aceptacion de una revision anterior se presenta como «Revisar vigencia» y no cuenta (AC3).",
	"Lector de pantalla real: NOT_RUN (sin lector de pantalla en el entorno; queda la evidencia de foco, teclado y ARIA de los recorridos).",
	"Pintura del anillo de foco: NOT_RUN como afirmacion pixel; la regla :focus-visible heredada no se aserta en raster.",
]

NOT_RUN = [
	"lector de pantalla real (sin SR en el entorno; evidencia de foco/teclado/ARIA en journeys)",
	"pintura del anillo de foco (regla heredada, sin afirmacion pixel)",
	"expediente en modo creacion: solo se renderiza la guarda «Guarda la tarea para generar su expediente.» (sin tarea no hay store de evidencia)",
	"pantalla Ejecuciones (R9-22): los botones de ejecuciones navegan a la vista declarada existente; la pantalla misma es de R9-22",
	"propuestas: reservado a R9-20 (sin endpoint de lista; la seccion se omite en vez de simular un conteo)",
	"perfil hosted: las escrituras de evidencia fallan cerradas (503) por contrato y la exportacion lee con el mismo confinamiento que la lectura; no ejercitado en este arnes local",
	"correccion medida de la revision independiente: pendiente (esta corrida es la primera evidencia de R9-11)",
]

RISKS = [
	"La aceptacion cuenta solo contra la revision vigente que observo el informe fresco (requireFreshness=true): guardar la tarea con cualquier cambio deja la evidencia anterior como «Revisar vigencia» hasta aceptar de nuevo. Es el comportamiento AC3 pedido, pero quien espere que «aceptada» sobreviva a una edicion menor vera el criterio como no aceptado.",
	"El soporte declarado desde la hoja nunca deriva «verified» (eso exige ejecucion real por CLI/MCP con --run): se presenta como «Disponible» si su artefacto resuelve y «Declarada» en caso contrario. El slice de frescura del contrato solo degrada a stale-revision los soportes verified; la hoja aplica la misma regla de revision observada a la aceptacion para cumplir AC3, sin tocar la derivacion Rust.",
	"Los localizadores de artefacto se guardan verbatim por contrato (nunca se copian ni se abren al escribir): uno absoluto o que escape del proyecto se almacena pero deriva not-available sin estadisticas ni aperturas (medido en api_negatives). La hoja solo ofrece archivos autorizados clasificados por Rust; la ruta de apertura pasa por las rutas confinadas existentes y nunca muestra rutas absolutas del servidor (los localizadores absolutos heredados se muestran con «…/» + nombre).",
	"El actor de la evidencia y de la aceptacion es el actor local almacenado (hodei-local-actor, «local» por defecto): la aceptacion lo declara explicitamente en el contrato (acceptBy) y nunca lo sustituye por el responsable de la tarea.",
	"El veredicto numerico se lee junto a element_slices: cualquier exceso sobre el 1% queda descompuesto por elemento (grupos + resto reconciliado) y las excepciones acotan su causa medida. La revision independiente debe aceptar o rechazar cada excepcion.",
]


def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB320 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB320 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB320 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb320-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-320",
		"alcance": "R9-11 pestana Expediente de la ficha Studio (evidencia por criterio y revision, aceptacion, referencias, ficheros, actividad y descarga sobre los contratos Rust existentes de evidencia)",
		"metodo": {
			"regions": "sheet crop x=[W-980,W) desktop, x=[0,W) mobile, y=[0,H) with the Expediente tab active (expediente; rail R9-02 excluded)",
			"bands": "cabecera/titulo/pestanas/version/caja/verificar/preguntas/evidencias/documentos/pie, cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is EXPEDIENTE_EDGE_KEYS only: the meta_pill and version rects are measured in the element slices, not in edge_deltas, so the edge claim does not cover the wider sha-labelled pill or version row (same root cause, exception 2); at 390 the foot/save/discard rects fall below the fold outside the delivered region (the omitted Propuestas line shifts their flow position) and are excluded from the mobile edge scope",
			"flats": "median RGB patches within +/-5 per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel in Playwright; every write re-read on disk (task file sha256 unchanged by evidence writes, evidence store file sha, whole-backlog tree diff excluding the store), by CLI (task evidence list/export --json field by field, task edit revision bumps, executed support deriving stale-revision under --require-freshness) and direct API negatives (stale expectedTaskRevision 409, accept without actor 400, outside-perimeter locators stored but not-available, GET evidence/export records equal to CLI export); the missing-file negative asserts no absolute server path in the sheet text",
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
	seed_dep_run1: dict[str, Any] = {}
	seed_dep_run2: dict[str, Any] = {}
	conv_dump: dict[str, Any] = {}
	try:
		visual_rows, manifest = load_visual(kit_root)
		kit_check = verify_references(kit_root, manifest)
		manifest_doc = {
			"visual_rows": len(visual_rows),
			"unique_references": len(manifest),
			"r9_11_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-11"),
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
		for seed_key in (DETAIL_SEED_KEY,):
			if not allocated.get(seed_key):
				integrity_failures.append(f"seed key {seed_key} has no allocated id")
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
				seed_dep_run1 = _seed_cross_project_dep(server1, allocated)
				run1_cases = capture_cases(browser, server1, kit_root, proto, runs_dir, "run1", allocated)
				project_dir1 = copy1 / id_map["projects"]["HOD"]["dir"]
				conv_dump = expediente_dump(server1, Path(binary), project_dir1, allocated)
				journeys = run_journeys(browser, server1, Path(binary), project_dir1, allocated)
				negatives_api = api_negatives(server1, Path(binary), project_dir1, allocated)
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
				seed_dep_run2 = _seed_cross_project_dep(server2, allocated)
				run2_cases = capture_cases(browser, server2, kit_root, proto, runs_dir, "run2", allocated)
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
		if not all(d["ok"] for d in determinism) or len(determinism) != 3:
			integrity_failures.append(f"run1/run2 determinism diverged: {determinism}")
		receipt["visual"]["determinism"] = determinism
		receipt["visual"]["element_slices_run1"] = {
			f'{case["state"]}-{case["width"]}': case.get("element_slices")
			for case in run1_cases
		}
		receipt["journeys"] = journeys
		receipt["expediente_dump"] = conv_dump
		receipt["negatives_api"] = negatives_api
		receipt["seed_cli"] = {"run1": {k: cli_run1.get(k) for k in ("checked", "mismatches") if k in cli_run1},
		                       "run2": {k: cli_run2.get(k) for k in ("checked", "mismatches") if k in cli_run2}}
		receipt["seed"]["cross_project_dep_completion"] = {
			"run1": seed_dep_run1, "run2": seed_dep_run2,
			"note": "La semilla compartida escribe dependencies: [] para la arista entre proyectos HOD-101 -> ND-101 (medido en disco); el arnes la completa por el PUT del proyecto propietario tras el cotejo CLI y antes de capturar, en ambas copias.",
		}
		journey_failures = [name for name, entry in journeys.items()
		                    if name != "_page_errors" and entry.get("result") != "PASS"]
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
			and allocated.get(DETAIL_SEED_KEY)
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run1_cases)
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2_cases)
			and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
			and not journey_failures
		)
		receipt["verdict"] = "PASS" if product_pass else "FAIL"
		receipt["verdict_detail"] = (
			"expediente region within R9-11 tolerances and journeys pass"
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
		print(f"HDB320 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB320 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB320 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB320 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB320-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-320", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb320-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/expediente-1440.png"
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

		with tempfile.TemporaryDirectory(prefix="hdb320-region-") as tmp:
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
			ok_same = region_compare320(ref_p, same_p, (0, 0, 400, 200), "expediente")
			ok_shift = region_compare320(ref_p, shifted_p, (0, 0, 400, 200), "expediente")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			empty_land = {"head": {"x": 20, "y": 20, "w": 40, "h": 20}, "title": None, "meta": None,
			              "tabs": None, "version": None, "export_btn": None, "box_title": None,
			              "impedimentos": None, "reserva": None, "gestionar": None, "box": None,
			              "verificar_titulo": None, "verificar_item": None, "preguntas_titulo": None,
			              "evidencias_titulo": None, "docs_titulo": None, "ejecuciones_titulo": None,
			              "foot": None}
			proto_land = dict(empty_land)
			cand_land = dict(empty_land)
			ok_sliced = region_compare320(ref_p, sliced_p, (0, 0, 400, 200), "expediente", None, proto_land, cand_land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-head", groups.get("cabecera", {}).get("pixels_over") == 800, str(groups.get("cabecera", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB320-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB320-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB320-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB320-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB320-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB320-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB320-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-11 expediente tab harness and receipt (HDB-320).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB320_KIT", "/tmp/muse-r9-hdb320")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-320")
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








