#!/usr/bin/env python3
"""R9-12 cross-project library harness and receipt (HDB-321).

Extends the R9 harness family (``hdb320_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the two delivered R9-12 surfaces — the
Biblioteca page (library) and the Importar Markdown side panel
(importar) — over the workspace lab copy. Journeys search and
group by project, follow a document link to its origin and back
with the search context intact, import a real Markdown file with
preview into another project, open the imported document and a
task and return, replace a repeated title only after an explicit
destination choice, and prove that cancel, oversize, bad-extension
and invalid-UTF-8 picks write nothing. Every CLI contrast re-reads
bytes on disk (`doc view`, document API) against the source file.

Exit-code contract (no false successes), mirroring HDB-320:

- ``0`` — harness integrity holds (references verify, seed/CLI
  agrees, both capture runs agree, journeys executed, negatives
  detected). The product verdict lives in the receipt;
  ``--strict-product`` also exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):
library — content crop ``x=[234,W)`` desktop / ``x=[0,W)`` mobile,
``y=[0,H)`` (rail R9-02 excluded); importar — side panel crop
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

STATES = ["library", "importar"]
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
PANEL_WIDTH = 540
RAIL_WIDTH = 234
IMPORT_MAX_BYTES = 262_144


def region_box(state: str, width: int, height: int) -> tuple[int, int, int, int]:
	"""Delivered region (x0, y0, x1, y1) for a state at a viewport size."""
	if state == "importar":
		if width <= 390:
			return (0, 0, width, height)
		return (width - PANEL_WIDTH, 0, width, height)
	# library: the content area; the rail belongs to R9-02.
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
	if state == "importar":
		head_bottom = _rect_bottom(landmarks.get("head"), 68)
		select_top = _band_int(landmarks, "project_select", head_bottom + 40)
		input_top = _band_int(landmarks, "file_input", select_top + 80)
		return [
			("cabecera", 0, head_bottom),
			("proyecto", head_bottom, select_top + 40),
			("formulario", select_top + 40, input_top),
			("archivo", input_top, height),
		]
	title_row_bottom = _rect_bottom(landmarks.get("title_row"), 110)
	count_top = _band_int(landmarks, "count_row", title_row_bottom + 10)
	cards_top = _band_int(landmarks, "cards", count_top + 50)
	refs_title_top = _band_int(landmarks, "refs_title", cards_top + 200)
	refs_box_bottom = _rect_bottom(landmarks.get("refs_box"), height)
	return [
		("cabecera", 0, title_row_bottom),
		("resumen", title_row_bottom, cards_top),
		("tarjetas", cards_top, refs_title_top),
		("referencias", refs_title_top, min(refs_box_bottom, height)),
		("resto", min(refs_box_bottom, height), height),
	]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	if state == "importar":
		panel = landmarks.get("panel")
		if panel:
			points["panel_paper"] = (panel["x"] + panel["w"] - 30.0, panel["y"] + 12.0)
		head = landmarks.get("head")
		if head:
			points["head_paper"] = (head["x"] + head["w"] / 2.0, head["y"] + 12.0)
	else:
		pill = landmarks.get("pill_hod")
		if pill:
			points["pill_tint"] = (pill["x"] + 3.0, pill["y"] + pill["h"] / 2.0)
		card = landmarks.get("card_hod")
		if card:
			points["card_paper"] = (card["x"] + 6.0, card["y"] + 6.0)
		refs = landmarks.get("refs_box")
		if refs:
			points["refs_paper"] = (refs["x"] + 6.0, refs["y"] + 6.0)
		button = landmarks.get("import_btn")
		if button:
			points["import_paper"] = (button["x"] + 6.0, button["y"] + button["h"] / 2.0)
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
	if state == "importar":
		groups = [
			("cabecera", _one(proto, "head"), _one(cand, "head")),
			("titulo_panel", _one(proto, "title"), _one(cand, "title")),
			("cerrar", _one(proto, "close_btn"), _one(cand, "close_btn")),
			("proyecto_select", _one(proto, "project_select"), _one(cand, "project_select")),
			("nota", _one(proto, "note"), _one(cand, "note")),
			("archivo", _one(proto, "file_input"), _one(cand, "file_input")),
			("panel", _one(proto, "panel"), _one(cand, "panel")),
		]
	else:
		groups = [
			("titulo", _one(proto, "title"), _one(cand, "title")),
			("resumen", _one(proto, "count_row"), _one(cand, "count_row")),
			("importar", _one(proto, "import_btn"), _one(cand, "import_btn")),
			("tarjeta_hod", _one(proto, "card_hod"), _one(cand, "card_hod")),
			("tarjeta_pk", _one(proto, "card_pk"), _one(cand, "card_pk")),
			("tarjeta_nd", _one(proto, "card_nd"), _one(cand, "card_nd")),
			("documentos_titulo", _one(proto, "docs_title"), _one(cand, "docs_title")),
			("documento_1", _one(proto, "doc_btn_1"), _one(cand, "doc_btn_1")),
			("meta_documento_1", _one(proto, "doc_meta_1"), _one(cand, "doc_meta_1")),
			("decisiones_titulo", _one(proto, "decisions_title"), _one(cand, "decisions_title")),
			("decision_1", _one(proto, "decision_btn"), _one(cand, "decision_btn")),
			("referencias_titulo", _one(proto, "refs_title"), _one(cand, "refs_title")),
			("caja_referencias", _one(proto, "refs_box"), _one(cand, "refs_box")),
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
			"El resto no atribuido a rects de slice es inferencia causal apoyada en bands, "
			"no medicion del propio slicer; el slicer solo mide los grupos. En library el "
			"resto coincide pixel a pixel con la banda cabecera (cabecera compartida sobre "
			"el titulo; el rect head no es grupo de slice en library) y la banda resumen "
			"--donde vive el buscador candidato-- mide 0 dentro de su rect."
			if state == "library" else
			"El resto no atribuido a rects del prototipo es inferencia causal (desplazamientos "
			"en huecos entre rects), no medicion del slicer; el slicer solo mide los grupos."),
	}


def region_compare321(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str = "library",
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


LIBRARY_EDGE_KEYS = (
	"title", "title_row", "count_row", "import_btn", "cards",
	"card_hod", "card_pk", "card_nd", "docs_title", "doc_btn_1",
	"decisions_title", "decision_btn", "refs_title", "refs_box",
)

IMPORTAR_EDGE_KEYS = (
	"panel", "head", "title", "close_btn", "project_label", "project_select", "note", "file_input",
)


def edge_compare321(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


PROTO_LIBRARY_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const main = document.querySelector('#mainContent') || document.body;
  const ws = document.querySelector('#workspace');
  const countSpan = Array.from(main.querySelectorAll('span')).find(s => (s.textContent || '').includes('registros activos'));
  const countRow = countSpan ? countSpan.parentElement : null;
  const buttons = Array.from(main.querySelectorAll('button'));
  const btnByText = (t) => buttons.find(b => (b.textContent || '').includes(t)) || null;
  const tri = main.querySelector('.tri');
  const cards = tri ? Array.from(tri.querySelectorAll('.box')) : [];
  const card0 = cards[0] || null;
  const strongIn = (root, t) => root ? Array.from(root.querySelectorAll('strong')).find(s => (s.textContent || '').trim().startsWith(t)) || null : null;
  const docBtn = card0 ? Array.from(card0.querySelectorAll('button')).find(b => (b.textContent || '').includes('Guía de revisión')) || null : null;
  const docDiv = docBtn ? docBtn.parentElement : null;
  const refsTitle = ws ? Array.from(ws.querySelectorAll('h2')).find(x => (x.textContent || '').includes('Archivos y referencias')) || null : null;
  const refsBox = refsTitle && refsTitle.nextElementSibling && refsTitle.nextElementSibling.classList.contains('box')
    ? refsTitle.nextElementSibling
    : (refsTitle ? refsTitle.parentElement.querySelectorAll('.box')[0] || null : null);
  const h1 = ws ? ws.querySelector('h1') : null;
  return {
    panel: rect(ws),
    head: rect(document.querySelector('#topbar')),
    title: rect(h1),
    title_row: rect(h1 ? h1.parentElement : null),
    count_row: rect(countRow),
    summary: rect(countSpan),
    import_btn: rect(btnByText('Importar Markdown')),
    search: null,
    cards: rect(tri),
    card_hod: rect(cards[0]),
    card_pk: rect(cards[1]),
    card_nd: rect(cards[2]),
    pill_hod: rect(card0 ? card0.querySelector('.pill') : null),
    docs_title: rect(strongIn(card0, 'Documentos')),
    doc_btn_1: rect(docBtn),
    doc_meta_1: rect(docDiv ? docDiv.querySelector('small') : null),
    decisions_title: rect(strongIn(card0, 'Decisiones')),
    decision_btn: rect(card0 ? Array.from(card0.querySelectorAll('button')).find(b => (b.textContent || '').includes('Conservar Markdown')) || null : null),
    refs_title: rect(refsTitle),
    refs_box: rect(refsBox),
    refs_task_btn: rect(refsBox ? Array.from(refsBox.querySelectorAll('button')).find(b => (b.textContent || '').includes('HOD-101')) || null : null),
    refs_code: rect(refsBox ? refsBox.querySelector('code') : null),
  };
}
"""

CAND_LIBRARY_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const cardByProject = (pid) => document.querySelector(`[data-testid="studio-library-card"][data-project-id="${pid}"]`);
  const card0 = cardByProject('hod');
  const docBtn = card0 ? card0.querySelector('[data-testid="studio-library-doc"]') : null;
  const titleEl = document.querySelector('[data-testid="studio-library"] h1');
  const summary = byId('studio-library-summary');
  return {
    panel: rect(document.querySelector('.studio-board-workspace')),
    head: rect(document.querySelector('[data-testid="studio-topbar"]') || document.querySelector('.studio-topbar') || document.querySelector('header')),
    title: rect(titleEl),
    title_row: rect(titleEl ? titleEl.parentElement : null),
    count_row: rect(summary ? summary.parentElement : null),
    summary: rect(summary),
    import_btn: rect(byId('studio-library-import-open')),
    search: rect(byId('studio-library-search')),
    cards: rect(byId('studio-library-cards')),
    card_hod: rect(card0),
    card_pk: rect(cardByProject('pk')),
    card_nd: rect(cardByProject('nd')),
    pill_hod: rect(card0 ? card0.querySelector('.studio-pill') : null),
    docs_title: rect(card0 ? card0.querySelector('[data-section="docs"] strong') : null),
    doc_btn_1: rect(docBtn),
    doc_meta_1: rect(docBtn && docBtn.parentElement ? docBtn.parentElement.querySelector('small') : null),
    decisions_title: rect(card0 ? card0.querySelector('[data-section="decisions"] strong') : null),
    decision_btn: rect(card0 ? card0.querySelector('[data-testid="studio-library-decision"]') : null),
    refs_title: rect(byId('studio-library-refs-title')),
    refs_box: rect(document.querySelector('[data-testid="studio-library-refbox"]')),
    refs_task_btn: rect(document.querySelector('[data-testid="studio-library-ref-task"]')),
    refs_code: rect(document.querySelector('[data-testid="studio-library-ref-code"]')),
  };
}
"""

PROTO_IMPORTAR_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const panel = document.querySelector('#panel');
  const labels = panel ? Array.from(panel.querySelectorAll('label')) : [];
  const paras = panel ? Array.from(panel.querySelectorAll('p')) : [];
  return {
    panel: rect(panel),
    head: rect(document.querySelector('#modalhead')),
    title: rect(document.querySelector('#modalTitle')),
    close_btn: rect(panel ? Array.from(document.querySelectorAll('#modalhead button')).find(b => (b.textContent || '').includes('Cerrar')) || null : null),
    project_label: rect(labels.find(l => (l.textContent || '').trim().startsWith('Proyecto')) || null),
    project_select: rect(document.querySelector('#mdp')),
    note: rect(paras.find(p => (p.textContent || '').includes('Elige un archivo')) || null),
    file_input: rect(panel ? panel.querySelector('input[type="file"]') : null),
  };
}
"""

CAND_IMPORTAR_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const panel = byId('studio-library-import-dialog');
  const header = panel ? panel.querySelector(':scope > div:first-child') : null;
  const labels = panel ? Array.from(panel.querySelectorAll('label')) : [];
  return {
    panel: rect(panel),
    head: rect(header),
    title: rect(panel ? panel.querySelector('h2') : null),
    close_btn: rect(panel ? panel.querySelector('button[aria-label="Cerrar"]') : null),
    project_label: rect(labels.find(l => (l.textContent || '').trim().startsWith('Proyecto')) || null),
    project_select: rect(byId('studio-library-import-project')),
    note: rect(panel ? Array.from(panel.querySelectorAll('p')).find(p => (p.textContent || '').includes('Elige un archivo')) || null : null),
    file_input: rect(byId('studio-library-import-file')),
  };
}
"""


def _proto_open_library(page: Any) -> None:
	nav = page.locator("#rail button", has_text="Biblioteca").first
	if not nav.is_visible():
		page.locator("#topbar button", has_text="Menú").first.click(timeout=10000)
		page.wait_for_timeout(500)
	nav.click(timeout=10000)
	page.wait_for_selector("#mainContent .tri .box", timeout=10000)
	page.wait_for_timeout(800)


def _proto_open_importar(page: Any) -> None:
	_proto_open_library(page)
	page.locator("#mainContent button", has_text="Importar Markdown").first.click(timeout=10000)
	page.wait_for_selector("#mdp", timeout=10000)
	page.wait_for_timeout(800)


def _reference_path(kit_root: Path, state: str, width: int) -> Path:
	if state == "importar":
		return kit_root / "referencia" / "estados" / f"importar-{width}.png"
	return kit_root / "referencia" / "pantallas" / f"library-{width}.png"


def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
	"""Render the kit prototype states locally: landmarks and raster check."""
	html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
	outdir = workdir / "proto-local"
	outdir.mkdir(parents=True, exist_ok=True)
	landmarks: dict[str, Any] = {}
	screenshots: dict[str, Path] = {}
	openers = {
		"library": (_proto_open_library, PROTO_LIBRARY_LANDMARKS_JS),
		"importar": (_proto_open_importar, PROTO_IMPORTAR_LANDMARKS_JS),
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
		cmp_result = region_compare321(reference, shot, box, state)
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
	if state == "importar":
		interactive = {"title", "close_btn", "project_select", "file_input"}
	else:
		interactive = {"import_btn", "doc_btn_1", "decision_btn", "refs_task_btn"}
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
	"""Capture the six Visual.csv R9-12 cases (library/importar x 3 sizes)."""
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
			page.goto(server.address + "/projects/hod/library")
			page.wait_for_selector('[data-testid="studio-library-summary"]', timeout=30000)
			page.wait_for_function(
				"() => (document.querySelector('[data-testid=\"studio-library-summary\"]')?.textContent || '').includes('registros activos')",
				timeout=30000,
			)
			page.wait_for_timeout(1000)
			if state == "importar":
				page.locator('[data-testid="studio-library-import-open"]').click(timeout=10000)
				page.wait_for_selector('[data-testid="studio-library-import-dialog"]', timeout=10000)
				page.wait_for_selector('[data-testid="studio-library-import-file"]', timeout=10000)
				page.wait_for_timeout(700)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			landmarks_js = CAND_IMPORTAR_LANDMARKS_JS if state == "importar" else CAND_LIBRARY_LANDMARKS_JS
			cand_landmarks = page.evaluate(landmarks_js)
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(state, proto_landmarks, height)
			reference = _reference_path(kit_root, state, width)
			box = region_box(state, width, height)
			pixels = region_compare321(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
			edge_keys = IMPORTAR_EDGE_KEYS if state == "importar" else LIBRARY_EDGE_KEYS
			edges = edge_compare321(proto_landmarks, cand_landmarks, width, edge_keys)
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


# Seed doc id (semilla.json) -> folder facet the library meta line shows.
DOC_FOLDERS = {1: "Guías", 2: "Guías", 3: "Guías", 5: "Operaciones"}


def _run_cli(binary: Path, cwd: Path, args: list[str]) -> tuple[int, str]:
	proc = subprocess.run(
		[str(binary), *args], cwd=str(cwd), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
		text=True, check=False, timeout=120,
	)
	return proc.returncode, (proc.stdout + proc.stderr)


def _seed_library_folders(binary: Path, master: Path, id_map: dict[str, Any]) -> dict[str, Any]:
	"""Import the seed folder facet through admitted CLI operations.

	The shared builder creates the seed docs with ``doc create`` +
	body update but never imports each doc's ``folder`` from
	semilla.json, so every managed doc lands at the docs root. The
	library meta line reads the folder from the document path, so
	the harness sets it with ``doc update <id> --path <folder>
	--type guide`` on the master copy before the run copies are
	made (declared in ``seed.library_folder_adjustment``).
	"""
	applied: list[dict[str, Any]] = []
	failures: list[str] = []
	for prefix, entry in sorted(id_map["projects"].items()):
		project_dir = master / entry["dir"]
		for seed_id_s, doc_id in sorted((entry.get("docs") or {}).items(), key=lambda kv: int(kv[0])):
			seed_id = int(seed_id_s)
			folder = DOC_FOLDERS.get(seed_id)
			if not folder:
				failures.append(f"{prefix} seed doc {seed_id}: no folder declared in DOC_FOLDERS")
				continue
			code, out = _run_cli(binary, project_dir, ["doc", "update", doc_id, "--path", folder, "--type", "guide"])
			path_line = next((ln for ln in out.splitlines() if ln.startswith("Path: ")), "")
			applied.append({
				"project_prefix": prefix, "seed_doc_id": seed_id, "doc_id": doc_id,
				"folder": folder, "rc": code, "output_tail": out.strip()[-200:], "path_line": path_line,
			})
			if code != 0:
				failures.append(f"{prefix} {doc_id} folder update failed: {out.strip()[:200]}")
	if failures:
		raise RuntimeError("; ".join(failures))
	return {"method": "doc update <id> --path <folder-semilla> --type guide via CLI on the master seed", "applied": applied}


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


def biblioteca_dump(server: WsServer, binary: Path, master: Path, id_map: dict[str, Any]) -> dict[str, Any]:
	"""Raw API + CLI dump of the seeded library state (pristine copy)."""
	out: dict[str, Any] = {}
	for prefix in ("HOD", "PK", "ND"):
		entry = id_map["projects"][prefix]
		project_dir = master / entry["dir"]
		pid = prefix.lower()
		report = _api_json(server, f"/projects/{pid}/api/work/library")
		docs = []
		for doc in report.get("documents") or []:
			docs.append({"id": doc.get("id"), "title": doc.get("title"), "type": doc.get("type"),
			             "path": doc.get("path"), "kind": doc.get("kind")})
		decisions = [{"id": d.get("id"), "title": d.get("title"), "status": d.get("status")}
		             for d in report.get("decisions") or []]
		out[prefix] = {
			"documents": docs, "decisions": decisions,
			"task_references": [
				{"task_id": t.get("taskId"), "title": t.get("title"),
				 "references": [r.get("value") for r in t.get("references") or []],
				 "attachments": [a.get("name") for a in t.get("attachments") or []]}
				for t in report.get("taskReferences") or []
			],
		}
	hod_dir = master / id_map["projects"]["HOD"]["dir"]
	hod_docs = id_map["projects"]["HOD"]["docs"]
	cli_doc1 = _cli_doc_view(binary, hod_dir, hod_docs["1"])
	_, body = _split_frontmatter(cli_doc1)
	out["cli_doc_view_hod_doc1"] = {
		"doc_id": hod_docs["1"], "source_sha256": hashlib.sha256(cli_doc1.encode("utf-8")).hexdigest(),
		"body_sha256": hashlib.sha256(body.encode("utf-8")).hexdigest(), "body_excerpt": body[:160],
	}
	return out


IMPORT_MD = "# Nota R9-12\n\nCuerpo importado desde la biblioteca.\n\n- Primer punto.\n"
REPLACE_MD = "# Reemplazo R9-12\n\nContenido que sustituye al documento existente.\n"
CANCEL_MD = "# Cancelada R9-12\n\nEste contenido nunca debe guardarse.\n"


def run_journeys(browser: Any, server: WsServer, binary: Path, workspace_copy: Path,
                 id_map: dict[str, Any]) -> dict[str, Any]:
	"""Real R9-12 journeys over the library page and its contracts."""
	results: dict[str, Any] = {}
	project_dirs = {
		prefix: workspace_copy / entry["dir"]
		for prefix, entry in id_map["projects"].items()
	}
	imports_dir = workspace_copy.parent / "journey-imports"
	imports_dir.mkdir(parents=True, exist_ok=True)
	(imports_dir / "Nota R9-12.md").write_text(IMPORT_MD, encoding="utf-8")
	(imports_dir / "Guía de revisión de cambios.md").write_text(REPLACE_MD, encoding="utf-8")
	(imports_dir / "cancelada.md").write_text(CANCEL_MD, encoding="utf-8")
	(imports_dir / "grande.md").write_bytes((("x" * 300_000) + "\n").encode("utf-8"))
	(imports_dir / "nota.exe").write_text("# Nota exe\n", encoding="utf-8")
	(imports_dir / "binaria.md").write_bytes(b"# Nota \xff\xfe binaria\n")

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

	def record(name: str, fn: Any) -> None:
		try:
			detail = fn() or {}
			results[name] = {"result": "PASS", "detail": detail}
		except Exception as exc:  # noqa: BLE001
			results[name] = {"result": "FAIL", "detail": {"error": f"{type(exc).__name__}: {str(exc)[:500]}"}}
		finally:
			try:
				if page.locator('[data-testid="studio-task-panel"]').count() > 0:
					page.keyboard.press("Escape")
					page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=3000)
					page.wait_for_timeout(300)
			except Exception:
				pass
			try:
				if page.locator('[data-testid="studio-library-import-dialog"]').count() > 0:
					page.keyboard.press("Escape")
					page.wait_for_selector('[data-testid="studio-library-import-dialog"]', state="detached", timeout=3000)
					page.wait_for_timeout(300)
			except Exception:
				pass

	def goto_library() -> None:
		page.goto(server.address + "/projects/hod/library")
		page.wait_for_selector('[data-testid="studio-library-summary"]', timeout=30000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-library-summary\"]')?.textContent || '').includes('registros activos')",
			timeout=30000,
		)
		page.wait_for_timeout(900)

	def card(pid: str) -> Any:
		return page.locator(f'[data-testid="studio-library-card"][data-project-id="{pid}"]')

	def card_titles(pid: str, testid: str) -> list[str]:
		return [t.strip() for t in card(pid).locator(f'[data-testid="{testid}"]').all_text_contents()]

	def open_import() -> None:
		page.locator('[data-testid="studio-library-import-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-library-import-dialog"]', timeout=10000)
		page.wait_for_selector('[data-testid="studio-library-import-file"]', timeout=10000)

	goto_library()

	def journey_buscar() -> dict[str, Any]:
		summary = page.locator('[data-testid="studio-library-summary"]').inner_text()
		cards = page.locator('[data-testid="studio-library-card"]').count()
		detail = {
			"summary": summary.strip(),
			"cards": cards,
			"hod_docs": card_titles("hod", "studio-library-doc"),
			"hod_decisions": card_titles("hod", "studio-library-decision"),
			"pk_docs": card_titles("pk", "studio-library-doc"),
			"nd_docs": card_titles("nd", "studio-library-doc"),
			"refs_boxes": page.locator('[data-testid="studio-library-refbox"]').count(),
			"refs_codes": [t.strip() for t in page.locator('[data-testid="studio-library-ref-code"]').all_text_contents()],
		}
		assert summary.strip() == "5 registros activos en 3 proyectos", detail
		assert cards == 3, detail
		assert detail["hod_docs"] == ["Guía de revisión de cambios", "Protocolo de relevo entre agentes"], detail
		assert detail["hod_decisions"] == ["Conservar Markdown como fuente de verdad"], detail
		assert detail["pk_docs"] == ["Salida de consola y eventos"], detail
		assert detail["nd_docs"] == ["Manual de animación"], detail
		assert "https://github.com/Rubentxu/hodei-boards" in detail["refs_codes"], detail
		assert "crates/hodei-boards/src/work_experience.rs" in detail["refs_codes"], detail
		page.locator('[data-testid="studio-library-search"]').fill("Consola")
		page.wait_for_timeout(600)
		detail["search_consola_pk_docs"] = card_titles("pk", "studio-library-doc")
		detail["search_consola_hod_docs"] = card_titles("hod", "studio-library-doc")
		assert detail["search_consola_pk_docs"] == ["Salida de consola y eventos"], detail
		assert detail["search_consola_hod_docs"] == [], detail
		page.locator('[data-testid="studio-library-search"]').fill("")
		page.wait_for_timeout(600)
		assert card_titles("hod", "studio-library-doc") == detail["hod_docs"], detail
		detail["search_cleared_restores"] = True
		return detail

	def journey_enlace() -> dict[str, Any]:
		page.locator('[data-testid="studio-library-search"]').fill("Guía")
		page.wait_for_timeout(600)
		link = card("hod").locator('[data-testid="studio-library-doc"]').first
		href = link.get_attribute("href") or ""
		link.click(timeout=10000)
		page.wait_for_function(
			"() => location.pathname.includes('/documentation/') && document.body.innerText.includes('Guía de revisión de cambios')",
			timeout=15000,
		)
		page.wait_for_timeout(900)
		detail_url = page.url
		page.go_back()
		page.wait_for_selector('[data-testid="studio-library-summary"]', timeout=15000)
		page.wait_for_timeout(900)
		search_value = page.locator('[data-testid="studio-library-search"]').input_value()
		assert "/documentation/" in detail_url, detail_url
		assert search_value == "Guía", {"detail_url": detail_url, "search_after_back": search_value}
		return {"href": href, "detail_url": detail_url, "search_after_back": search_value}

	def journey_importar() -> dict[str, Any]:
		before = _tree_snapshot_workspace(workspace_copy)
		goto_library()
		open_import()
		page.locator('[data-testid="studio-library-import-project"]').select_option("pk")
		page.locator('[data-testid="studio-library-import-file"]').set_input_files(str(imports_dir / "Nota R9-12.md"))
		page.wait_for_selector('[data-testid="studio-library-import-preview"]', timeout=10000)
		preview = page.locator('[data-testid="studio-library-import-preview"]').input_value()
		title_value = page.locator('[data-testid="studio-library-import-title"]').input_value()
		assert preview == IMPORT_MD, {"preview": preview[:120]}
		assert title_value == "Nota R9-12", title_value
		page.locator('[data-testid="studio-library-import-confirm"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-library-imported"]', timeout=15000)
		notice = page.locator('[data-testid="studio-library-imported"]').inner_text()
		page.wait_for_timeout(600)
		after = _tree_snapshot_workspace(workspace_copy)
		changed = _changed_keys(before, after)
		assert "PipelineK" in notice and "Nota R9-12" in notice, notice
		assert changed and all(k.startswith("project-pk/") for k in changed), changed
		docs_api = _api_json(server, "/projects/pk/api/docs")
		imported = next((d for d in docs_api if d.get("title") == "Nota R9-12"), None)
		assert imported is not None, docs_api
		new_id = imported["id"]
		raw = _api_json(server, f"/projects/pk/api/docs/{new_id}").get("rawContent", "")
		cli_source = _cli_doc_view(binary, project_dirs["PK"], new_id)
		_, cli_body = _split_frontmatter(cli_source)
		contrast = {
			"source_sha256": hashlib.sha256(IMPORT_MD.encode("utf-8")).hexdigest(),
			"preview_equals_source": preview == IMPORT_MD,
			"raw_content_sha256": hashlib.sha256(raw.encode("utf-8")).hexdigest(),
			"raw_equals_source_minus_trailing_newline": raw == IMPORT_MD[:-1],
			"cli_doc_view_body_equals_source": cli_body == IMPORT_MD,
			"cli_doc_view_body_sha256": hashlib.sha256(cli_body.encode("utf-8")).hexdigest(),
		}
		assert contrast["raw_equals_source_minus_trailing_newline"], contrast
		assert contrast["cli_doc_view_body_equals_source"], contrast
		# Open the imported document in its owning project and return.
		link = card("pk").locator('[data-testid="studio-library-doc"]', has_text="Nota R9-12").first
		link.click(timeout=10000)
		page.wait_for_function(
			"() => document.body.innerText.includes('Cuerpo importado desde la biblioteca')",
			timeout=15000,
		)
		page.wait_for_timeout(700)
		page.go_back()
		page.wait_for_selector('[data-testid="studio-library-summary"]', timeout=15000)
		page.wait_for_timeout(900)
		# Open HOD-101 from the references section and return.
		task_btn = page.locator('[data-testid="studio-library-ref-task"]').first
		task_btn.click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
		page.wait_for_timeout(900)
		panel_title = page.locator('[data-testid="studio-task-panel"] [data-testid="studio-task-title"]').input_value()
		assert panel_title == "Validar el destino de cada propuesta", panel_title
		page.keyboard.press("Escape")
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=10000)
		page.wait_for_selector('[data-testid="studio-library-summary"]', timeout=10000)
		return {
			"notice": notice.strip(), "new_doc_id": new_id, "changed_keys": changed,
			"contrast": contrast, "task_panel_opened": True, "returned_to_library": True,
		}

	def journey_duplicado() -> dict[str, Any]:
		goto_library()
		before = _tree_snapshot_workspace(workspace_copy)
		open_import()
		page.locator('[data-testid="studio-library-import-project"]').select_option("hod")
		page.locator('[data-testid="studio-library-import-file"]').set_input_files(
			str(imports_dir / "Guía de revisión de cambios.md"))
		page.wait_for_selector('[data-testid="studio-library-import-preview"]', timeout=10000)
		page.wait_for_selector('[data-testid="studio-library-import-duplicate"]', timeout=10000)
		confirm = page.locator('[data-testid="studio-library-import-confirm"]')
		disabled_without_choice = confirm.is_disabled()
		mid_tree = _tree_snapshot_workspace(workspace_copy)
		assert disabled_without_choice, "confirm must stay disabled until a destination is chosen"
		assert _changed_keys(before, mid_tree) == [], _changed_keys(before, mid_tree)
		page.locator('[data-testid="studio-library-import-destination-replace"]').click(timeout=10000)
		assert not confirm.is_disabled()
		confirm.click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-library-imported"]', timeout=15000)
		notice = page.locator('[data-testid="studio-library-imported"]').inner_text()
		page.wait_for_timeout(600)
		after = _tree_snapshot_workspace(workspace_copy)
		changed = _changed_keys(before, after)
		hod_doc1 = id_map["projects"]["HOD"]["docs"]["1"]
		cli_source = _cli_doc_view(binary, project_dirs["HOD"], hod_doc1)
		_, cli_body = _split_frontmatter(cli_source)
		docs_api = _api_json(server, "/projects/hod/api/docs")
		cli_body_equals_replacement = cli_body == REPLACE_MD
		hod_doc_count_after_replace = len(docs_api)
		assert cli_body_equals_replacement, {"cli_body": cli_body[:200]}
		assert hod_doc_count_after_replace == 2, hod_doc_count_after_replace
		return {
			"disabled_without_choice": disabled_without_choice,
			"no_write_before_choice": True,
			"notice": notice.strip(),
			"changed_keys": changed,
			"cli_body_equals_replacement": cli_body_equals_replacement,
			"hod_doc_count_after_replace": hod_doc_count_after_replace,
			"hod_titles_after_replace": sorted(d.get("title", "") for d in docs_api),
		}

	def journey_cancelar() -> dict[str, Any]:
		goto_library()
		before = _tree_snapshot_workspace(workspace_copy)
		open_import()
		page.locator('[data-testid="studio-library-import-project"]').select_option("pk")
		page.locator('[data-testid="studio-library-import-file"]').set_input_files(str(imports_dir / "cancelada.md"))
		page.wait_for_selector('[data-testid="studio-library-import-preview"]', timeout=10000)
		page.locator('[data-testid="studio-library-import-cancel"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-library-import-dialog"]', state="detached", timeout=10000)
		after = _tree_snapshot_workspace(workspace_copy)
		changed = _changed_keys(before, after)
		assert changed == [], changed
		return {"tree_identical_after_cancel": True, "changed_keys": changed}

	def journey_rechazados() -> dict[str, Any]:
		goto_library()
		out: dict[str, Any] = {}
		for key, filename, needle in (
			("oversize", "grande.md", "256 KiB"),
			("extension", "nota.exe", ".md, .txt, .markdown"),
			("utf8", "binaria.md", "UTF-8"),
		):
			before = _tree_snapshot_workspace(workspace_copy)
			open_import()
			page.locator('[data-testid="studio-library-import-file"]').set_input_files(str(imports_dir / filename))
			page.wait_for_selector('[data-testid="studio-library-import-error"]', timeout=10000)
			message = page.locator('[data-testid="studio-library-import-error"]').inner_text()
			after = _tree_snapshot_workspace(workspace_copy)
			changed = _changed_keys(before, after)
			out[key] = {"message": message.strip(), "tree_unchanged": changed == [], "changed_keys": changed}
			assert needle in message, out[key]
			assert changed == [], out[key]
			page.keyboard.press("Escape")
			page.wait_for_selector('[data-testid="studio-library-import-dialog"]', state="detached", timeout=10000)
			page.wait_for_timeout(400)
		return out

	def journey_clasico() -> dict[str, Any]:
		page.evaluate("localStorage.setItem('hodei.studioNavigation', 'off')")
		page.reload()
		page.wait_for_selector('[data-testid="studio-library-summary"]', timeout=30000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-library-summary\"]')?.textContent || '').includes('registros activos')",
			timeout=30000,
		)
		page.wait_for_timeout(900)
		cards = page.locator('[data-testid="studio-library-card"]').count()
		page.evaluate("localStorage.setItem('hodei.studioNavigation', 'on')")
		assert cards == 3, cards
		return {"classic_mode_cards": cards, "classic_mode_renders_library": True}

	def journey_tarea_enlace() -> dict[str, Any]:
		goto_library()
		task_btn = page.locator('[data-testid="studio-library-ref-task"]').first
		href = task_btn.get_attribute("href") or ""
		assert href == "/projects/hod/board/HOD-101/validar-el-destino-de-cada-propuesta", href
		task_btn.click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
		page.wait_for_timeout(800)
		panel_title = page.locator('[data-testid="studio-task-panel"] [data-testid="studio-task-title"]').input_value()
		assert panel_title == "Validar el destino de cada propuesta", panel_title
		page.keyboard.press("Escape")
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=10000)
		return {"href": href, "task_opened_from_refs": True}

	record("buscar_y_agrupar", journey_buscar)
	record("enlace_origen_y_volver", journey_enlace)
	record("importar_abrir_y_volver", journey_importar)
	record("duplicado_destino_explicito", journey_duplicado)
	record("cancelar_sin_escritura", journey_cancelar)
	record("rechazados_sin_escritura", journey_rechazados)
	record("tarea_desde_referencias", journey_tarea_enlace)
	record("clasico_renderiza", journey_clasico)
	results["_page_errors"] = page_errors
	context.close()
	return results


def api_negatives(server: WsServer, binary: Path, workspace_copy: Path,
                  id_map: dict[str, Any]) -> dict[str, Any]:
	"""Direct import-contract negatives on the HOD project (after journeys).

	- A repeated title without destination answers 409 with the
	  existing document identity and writes nothing.
	- destination=replace with a wrong replaceId answers 409 and
	  writes nothing; without replaceId it answers 400.
	- Oversize, empty, invalid-type and empty-title bodies answer
	  400 and write nothing (whole-workspace tree hashes
	  before/after).
	- destination=create with the same title, chosen explicitly,
	  imports as a new document whose bytes contrast by CLI.
	- Explicit creates with CRLF line endings and with a leading
	  U+FEFF import as new documents whose CLI bodies contrast
	  byte for byte.
	"""
	out: dict[str, Any] = {}
	checks: dict[str, bool] = {}
	hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
	hod_doc1 = id_map["projects"]["HOD"]["docs"]["1"]
	base = "/projects/hod/api/work/library/import"

	def call(body: dict[str, Any]) -> dict[str, Any]:
		data = json.dumps(body).encode("utf-8")
		req = urllib.request.Request(
			server.address + base, data=data,
			headers={"Content-Type": "application/json"}, method="POST")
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

	before = _tree_snapshot_workspace(workspace_copy)

	dup = call({"title": "Guía de revisión de cambios", "content": "# Negativo R9-12\n"})
	out["duplicate_without_destination"] = dup
	checks["duplicate_without_destination_409"] = dup["http_status"] == 409
	checks["duplicate_names_existing"] = (dup.get("json") or {}).get("existingId") == hod_doc1

	wrong_replace = call({
		"title": "Guía de revisión de cambios", "content": "# Negativo R9-12\n",
		"destination": "replace", "replaceId": "doc-999",
	})
	out["replace_wrong_id"] = wrong_replace
	checks["replace_wrong_id_409"] = wrong_replace["http_status"] == 409

	replace_no_id = call({
		"title": "Guía de revisión de cambios", "content": "# Negativo R9-12\n",
		"destination": "replace",
	})
	out["replace_without_replaceid"] = replace_no_id
	checks["replace_without_replaceid_400"] = replace_no_id["http_status"] == 400

	empty_title = call({"title": "   ", "content": "hola\n"})
	out["empty_title"] = empty_title
	checks["empty_title_400"] = empty_title["http_status"] == 400

	oversize = call({"title": "Negativo grande R9-12", "content": "x" * 300_000})
	out["oversize"] = oversize
	checks["oversize_400"] = oversize["http_status"] == 400

	empty = call({"title": "Negativo vacio R9-12", "content": "  \n"})
	out["empty_content"] = empty
	checks["empty_content_400"] = empty["http_status"] == 400

	bad_type = call({"title": "Negativo tipo R9-12", "content": "hola\n", "type": "bogus"})
	out["invalid_type"] = bad_type
	checks["invalid_type_400"] = bad_type["http_status"] == 400

	mid = _tree_snapshot_workspace(workspace_copy)
	changed_mid = _changed_keys(before, mid)
	out["changed_keys_after_refusals"] = changed_mid
	checks["refusals_write_nothing"] = changed_mid == []

	created = call({
		"title": "Guía de revisión de cambios",
		"content": "# Copia explicita R9-12\n\nDestino create elegido.\n",
		"destination": "create",
	})
	out["explicit_create_with_same_title"] = created
	created_json = created.get("json") or {}
	checks["explicit_create_201_new_id"] = (
		created["http_status"] == 201
		and bool(created_json.get("id"))
		and created_json.get("id") != hod_doc1
		and created_json.get("destination") == "create"
	)
	new_id = str(created_json.get("id") or "")
	if new_id:
		cli_source = _cli_doc_view(binary, hod_dir, new_id)
		_, cli_body = _split_frontmatter(cli_source)
		out["explicit_create_cli_body"] = cli_body
		checks["explicit_create_cli_bytes"] = cli_body == "# Copia explicita R9-12\n\nDestino create elegido.\n"
	else:
		checks["explicit_create_cli_bytes"] = False

	for label, title, content in (
		("crlf", "CRLF R9-12", "# CRLF R9-12\r\n\r\nSegunda linea.\r\n"),
		("bom", "BOM R9-12", "\ufeff# BOM R9-12\n\nCon BOM inicial.\n"),
	):
		created_case = call({"title": title, "content": content})
		out[f"{label}_explicit_create"] = created_case
		created_case_json = created_case.get("json") or {}
		checks[f"{label}_create_201"] = (
			created_case["http_status"] == 201
			and bool(created_case_json.get("id"))
			and created_case_json.get("destination") == "create"
		)
		case_id = str(created_case_json.get("id") or "")
		if case_id:
			case_source = _cli_doc_view(binary, hod_dir, case_id)
			_, case_body = _split_frontmatter(case_source)
			out[f"{label}_cli_body_sha256"] = hashlib.sha256(case_body.encode("utf-8")).hexdigest()
			out[f"{label}_source_sha256"] = hashlib.sha256(content.encode("utf-8")).hexdigest()
			checks[f"{label}_cli_bytes_equal"] = case_body == content
		else:
			checks[f"{label}_cli_bytes_equal"] = False

	after = _tree_snapshot_workspace(workspace_copy)
	out["changed_keys_after_creates"] = _changed_keys(before, after)
	out["checks"] = checks
	return out


EXCEPTIONS = [
	"Regiones entregadas = la pagina Biblioteca (library) y el panel Importar documento (importar) de R9-12. El rail queda fuera (R9-02). El buscador de la biblioteca no tiene rect en el prototipo (la pagina del kit no trae campo de busqueda; el AC1 lo exige): se mide en el inventario de controles como elemento solo-candidato y no forma parte de edge_deltas; su fila comparte altura con el boton Importar.",
	"Revision del registro (dato, no presentacion): el prototipo pinta «r1» junto a carpeta/estado en la linea meta de cada registro; el contrato Rust de documentos y decisiones no almacena un contador de revisiones, asi que el candidato omite el segmento «· rN» y muestra carpeta (subruta del documento) y numero real de tareas enlazadas. El coste en pixeles queda descompuesto en los slices de linea meta (doc_meta_1 y el resto de las tarjetas).",
	"Conteo de tareas enlazadas (dato de la semilla): el prototipo cuenta sobre su base embebida; el candidato cuenta los enlaces reales (documentation) de las tareas activas de la copia. En HOD, doc-1 enlaza 11 tareas en la semilla y la API excluye la draft (HOD-114), la archivada (HOD-115) y la subtarea (HOD-116): el candidato sirve y pinta 9 frente a las 10 de la base embebida. Cualquier diferencia de un digito queda en el slice de la linea meta correspondiente.",
	"Carpeta de la linea meta: la semilla compartida no importa el campo folder de semilla.json (crea los documentos en la raiz); el arnes lo completa por CLI (doc update --path <folder> --type guide) sobre la copia master antes de capturar, declarado en seed.library_folder_adjustment. Sin ese paso la linea meta mostraría el tipo en vez de la carpeta de la semilla.",
	"Importacion: el contrato nuevo POST /api/work/library/import valida antes de escribir (titulo, contenido <= 256 KiB no vacio, tipo del vocabulario de documentos) y exige destino explicito ante titulo repetido (409 en caso contrario); crea o reemplaza a traves del mismo almacen y serializacion de documentos (sobre el fresco con la revision del fichero), sin almacen paralelo. La preview es el textarea exacto del contenido enviado.",
	"Lector de pantalla real: NOT_RUN (sin lector de pantalla en el entorno; queda la evidencia de foco, teclado y ARIA de los recorridos).",
	"Pintura del anillo de foco: NOT_RUN como afirmacion pixel; la regla :focus-visible heredada no se aserta en raster.",
]

NOT_RUN = [
	"lector de pantalla real (sin SR en el entorno; evidencia de foco/teclado/ARIA en journeys)",
	"pintura del anillo de foco (regla heredada, sin afirmacion pixel)",
	"arrastrar y soltar archivos sobre el dialogo: la seleccion por input es la via del prototipo; el drop no se ejercita",
	"perfil hosted: el endpoint de importacion aplica el mismo confinamiento de directorio de documentos que la creacion y la puerta de escritura por registro antes de responder identidad de duplicado (404 uniforme sin permiso); esa puerta la cubre el focal Rust library_import y este arnes de navegador sigue siendo local",
	"modo de un solo proyecto (sin workspace): la pagina lee el proyecto servido y aplica la misma maqueta; la evidencia visual y de recorridos es sobre la copia workspace de laboratorio",
	"correccion medida de la revision independiente: pendiente (esta corrida es la primera evidencia de R9-12)",
]

RISKS = [
	"El titulo repetido se detecta sobre documentos gestionados del proyecto destino (sin distinguir mayusculas); un documento de tipo fichero con el mismo titulo visible no bloquea la importacion, que siempre crea un gestionado.",
	"Reemplazar conserva id, titulo, ruta, tipo (salvo tipo explicito), etiquetas y fecha de creacion del documento existente, y actualiza su fecha de modificacion; la serializacion gestionada anade la cabecera frontmatter y un salto de linea final si el contenido no lo trae (normalizacion medida en los contrastes: rawContent sin el salto final, cuerpo en disco identico al origen cuando este termina en un solo salto). La byte-exactitud medida cubre LF sin BOM por la via UI y, por API, CRLF y un BOM inicial como caracter U+FEFF (contrastes CLI crlf/bom en negatives_api); por la via UI un BOM inicial lo retira TextDecoder antes de la vista previa.",
	"El limite de 256 KiB se aplica sobre los bytes UTF-8 del contenido una vez decodificado; un archivo con otra codificacion se rechaza en la preview sin escribir nada.",
	"Los enlaces Nuevo de cada tarjeta abren el editor real del proyecto propietario (documentacion/decisiones nueva); la biblioteca no crea registros por esas vias.",
	"El veredicto numerico se lee junto a element_slices: cualquier exceso sobre el 1% queda descompuesto por elemento (grupos + resto reconciliado) y las excepciones acotan su causa medida. La revision independiente debe aceptar o rechazar cada excepcion.",
]


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-321" not in line]
	return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB321 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB321 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB321 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb321-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-321",
		"alcance": "R9-12 biblioteca transversal de todos los proyectos (busqueda, agrupacion por proyecto y tipo, enlaces a origen, archivos y referencias de las tareas) e importacion Markdown con vista previa sobre los contratos Rust de documentos",
		"metodo": {
			"regions": "library crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded); importar crop x=[W-540,W) desktop / x=[0,W) mobile, y=[0,H)",
			"bands": "library: cabecera/resumen/tarjetas/referencias/resto; importar: cabecera/proyecto/formulario/archivo, cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is LIBRARY_EDGE_KEYS / IMPORTAR_EDGE_KEYS only: the candidate-only search field and the proto-only summary span are measured in the control inventory, not in edge_deltas",
			"flats": "median RGB patches within +/-5 per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel in Playwright over the workspace lab copy; every write re-read on disk (whole-workspace tree SHA diffs), by CLI (doc view bodies byte-compared with the source files after the managed frontmatter envelope, declared trailing-newline normalization) and direct API negatives (duplicate without destination 409, wrong replaceId 409, replace without replaceId 400, empty title 400, oversize/empty/invalid-type 400, explicit create 201 with CLI byte contrast, CRLF and U+FEFF explicit creates with CLI byte contrast); cancel and rejected picks assert an identical tree before/after",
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
	folder_adj: dict[str, Any] = {}
	biblio_dump: dict[str, Any] = {}
	try:
		visual_rows, manifest = load_visual(kit_root)
		kit_check = verify_references(kit_root, manifest)
		manifest_doc = {
			"visual_rows": len(visual_rows),
			"unique_references": len(manifest),
			"r9_12_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-12"),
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
		folder_adj = _seed_library_folders(Path(binary), master, id_map)
		receipt["seed"] = {
			"projects": id_map["projects"],
			"board_counts_hod": id_map["board_counts_hod"],
			"board_counts_ok": counts_ok,
			"library_folder_adjustment": folder_adj,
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
				biblio_dump = biblioteca_dump(server1, Path(binary), master, id_map)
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
		receipt["biblioteca_dump"] = biblio_dump
		receipt["negatives_api"] = negatives_api
		receipt["seed_cli"] = {"run1": {k: cli_run1.get(k) for k in ("checked", "mismatches") if k in cli_run1},
		                       "run2": {k: cli_run2.get(k) for k in ("checked", "mismatches") if k in cli_run2}}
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
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run1_cases)
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2_cases)
			and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
			and not journey_failures
		)
		receipt["verdict"] = "PASS" if product_pass else "FAIL"
		receipt["verdict_detail"] = (
			"library/importar regions within R9-12 tolerances and journeys pass"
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
		print(f"HDB321 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB321 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB321 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB321 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB321-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-321", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb321-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/library-1440.png"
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

		with tempfile.TemporaryDirectory(prefix="hdb321-region-") as tmp:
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
			ok_same = region_compare321(ref_p, same_p, (0, 0, 400, 200), "library")
			ok_shift = region_compare321(ref_p, shifted_p, (0, 0, 400, 200), "library")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			empty_land = {"title": {"x": 20, "y": 20, "w": 40, "h": 20}, "count_row": None,
			              "import_btn": None, "card_hod": None, "card_pk": None, "card_nd": None,
			              "docs_title": None, "doc_btn_1": None, "doc_meta_1": None,
			              "decisions_title": None, "decision_btn": None, "refs_title": None,
			              "refs_box": None}
			proto_land = dict(empty_land)
			cand_land = dict(empty_land)
			ok_sliced = region_compare321(ref_p, sliced_p, (0, 0, 400, 200), "library", None, proto_land, cand_land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-title", groups.get("titulo", {}).get("pixels_over") == 800, str(groups.get("titulo", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB321-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB321-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB321-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB321-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB321-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB321-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB321-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-12 library harness and receipt (HDB-321).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB321_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-321")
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
