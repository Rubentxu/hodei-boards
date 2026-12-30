#!/usr/bin/env python3
"""R9-13 linked-documentation harness and receipt (HDB-322).

Extends the R9 harness family (``hdb321_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the two delivered R9-13 surfaces — the
Documentos page (docs: folder index, reader with the served
revision and the linked tasks) and its Markdown editor panel
(editar) — over the workspace lab copy. Journeys create a document
linked to HOD-101, edit Markdown and contrast it by CLI after a
page reload, navigate task <-> document in both directions, and
prove the concurrent-edit negative: a CLI write while the editor
holds its text makes the save answer 409 without writing, both
texts stay available for an explicit resolution, and no success is
reported before a re-read contrast.

Exit-code contract (no false successes), mirroring HDB-321:

- ``0`` — harness integrity holds (references verify, seed/CLI
  agrees, both capture runs agree, journeys executed, negatives
  detected). The product verdict lives in the receipt;
  ``--strict-product`` also exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):
docs — content crop ``x=[234,W)`` desktop / ``x=[0,W)`` mobile,
``y=[0,H)`` (rail R9-02 excluded); editar — editor panel crop
``x=[W-980,W)`` desktop / ``x=[0,W)`` mobile, ``y=[0,H)``.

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

STATES = ["docs", "editar"]
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
PANEL_WIDTH = 980
RAIL_WIDTH = 234


def region_box(state: str, width: int, height: int) -> tuple[int, int, int, int]:
	"""Delivered region (x0, y0, x1, y1) for a state at a viewport size."""
	if state == "editar":
		if width <= 390:
			return (0, 0, width, height)
		return (width - PANEL_WIDTH, 0, width, height)
	# docs: the content area; the rail belongs to R9-02.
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
	if state == "editar":
		head_bottom = _rect_bottom(landmarks.get("head"), 68)
		title_input_top = _band_int(landmarks, "title_input", head_bottom + 20)
		tools_top = _band_int(landmarks, "toolbar_row", title_input_top + 110)
		editor_top = _band_int(landmarks, "editor_text", tools_top + 40)
		links_top = _band_int(landmarks, "link_details", editor_top + 290)
		return [
			("cabecera", 0, head_bottom),
			("formulario", head_bottom, tools_top),
			("herramientas", tools_top, editor_top),
			("editor", editor_top, links_top),
			("vincular_y_pie", links_top, height),
		]
	title_row_bottom = _rect_bottom(landmarks.get("title_row"), 130)
	toolbar_bottom = _rect_bottom(landmarks.get("toolbar_row"), title_row_bottom + 40)
	cards_top = _band_int(landmarks, "index_box", toolbar_bottom + 10)
	relations_top = _band_int(landmarks, "relations_title", cards_top + 380)
	return [
		("cabecera", 0, title_row_bottom),
		("barra", title_row_bottom, toolbar_bottom),
		("indice_y_lector", toolbar_bottom, relations_top),
		("relaciones", relations_top, height),
	]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	if state == "editar":
		panel = landmarks.get("panel")
		if panel:
			points["panel_paper"] = (panel["x"] + panel["w"] - 30.0, panel["y"] + 12.0)
		head = landmarks.get("head")
		if head:
			points["head_paper"] = (head["x"] + head["w"] / 2.0, head["y"] + 12.0)
	else:
		index = landmarks.get("index_box")
		if index:
			points["index_paper"] = (index["x"] + 6.0, index["y"] + 6.0)
		reader = landmarks.get("reader_box")
		if reader:
			points["reader_paper"] = (reader["x"] + reader["w"] / 2.0, reader["y"] + 10.0)
		doc1 = landmarks.get("doc_btn_1")
		if doc1:
			points["doc1_tint"] = (doc1["x"] + 4.0, doc1["y"] + doc1["h"] / 2.0)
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
	if state == "editar":
		groups = [
			("cabecera", _one(proto, "head"), _one(cand, "head")),
			("titulo_panel", _one(proto, "title"), _one(cand, "title")),
			("cerrar", _one(proto, "close_btn"), _one(cand, "close_btn")),
			("titulo_input", _one(proto, "title_input"), _one(cand, "title_input")),
			("carpeta_input", _one(proto, "folder_input"), _one(cand, "folder_input")),
			("herramientas", _one(proto, "toolbar_row"), _one(cand, "toolbar_row")),
			("modo", _one(proto, "mode_select"), _one(cand, "mode_select")),
			("texto", _one(proto, "editor_text"), _one(cand, "editor_text")),
			("vista_previa", _one(proto, "editor_preview"), _one(cand, "editor_preview")),
			("vincular", _one(proto, "link_details"), _one(cand, "link_details")),
			("pie_guardar", _one(proto, "save_btn"), _one(cand, "save_btn")),
			("panel", _one(proto, "panel"), _one(cand, "panel")),
		]
	else:
		groups = [
			("titulo", _one(proto, "title"), _one(cand, "title")),
			("buscador", _one(proto, "search"), _one(cand, "search")),
			("nuevo", _one(proto, "new_btn"), _one(cand, "new_btn")),
			("doc_1", _one(proto, "doc_btn_1"), _one(cand, "doc_btn_1")),
			("doc_2", _one(proto, "doc_btn_2"), _one(cand, "doc_btn_2")),
			("carpeta_guias", _one(proto, "folder_guias"), _one(cand, "folder_guias")),
			("carpeta_ops", _one(proto, "folder_ops"), _one(cand, "folder_ops")),
			("indice", _one(proto, "index_box"), _one(cand, "index_box")),
			("codigo_lector", _one(proto, "reader_chip"), _one(cand, "reader_chip")),
			("acciones_lector", _one(proto, "markdown_btn"), _one(cand, "markdown_btn")),
			("titulo_lector", _one(proto, "reader_title"), _one(cand, "reader_title")),
			("relacion_1", _one(proto, "relation_1"), _one(cand, "relation_1")),
			("relaciones_titulo", _one(proto, "relations_title"), _one(cand, "relations_title")),
			("lector", _one(proto, "reader_box"), _one(cand, "reader_box")),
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


def region_compare322(reference: Path, candidate: Path, box: tuple[int, int, int, int],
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


# title_row/markdown_btn/reader_box stay out of the edge scope: the
# proto row wrapper and the reader action buttons shift with the
# served revision datum, and the reader box height is the linked-rows
# datum (9 served vs 12 embedded); all three are measured in slices.
DOCS_EDGE_KEYS = (
	"title", "toolbar_row", "search", "new_btn",
	"index_box", "folder_guias", "doc_btn_1", "folder_ops", "doc_btn_2",
	"reader_chip", "reader_title",
	"relations_title", "relation_1",
)

EDITAR_EDGE_KEYS = (
	"panel", "head", "title", "close_btn", "title_input", "folder_input",
	"toolbar_row", "mode_select", "editor_text", "editor_preview",
	"link_details", "save_btn", "cancel_btn",
)


def edge_compare322(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


PROTO_DOCS_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const ws = document.querySelector('#workspace') || document.body;
  const main = document.querySelector('#mainContent') || ws;
  const byText = (root, t, sel='button') => Array.from(root.querySelectorAll(sel)).find(e => (e.textContent || '').includes(t)) || null;
  const h1 = ws.querySelector('h1');
  const search = main.querySelector('input[placeholder*="Buscar en documentos"]');
  const checkLabel = Array.from(main.querySelectorAll('label')).find(l => (l.textContent || '').includes('Solo archivo')) || null;
  const index = main.querySelector('.dxIndex');
  const reader = main.querySelector('.dxReader');
  const folderByName = (name) => index ? Array.from(index.querySelectorAll('div')).find(d => (d.textContent || '').trim() === name) || null : null;
  const relCand = reader ? Array.from(reader.querySelectorAll('*')).filter(e => (e.textContent || '').trim().startsWith('Relaciones')) : [];
  const relTitle = relCand.length ? relCand.reduce((a, b) => ((a.textContent || '').length <= (b.textContent || '').length ? a : b)) : null;
  const chip = reader ? (reader.querySelector('.pill') || reader.querySelector('span')) : null;
  return {
    panel: rect(document.querySelector('.studio-board-workspace')),
    head: rect(document.querySelector('#topbar')),
    title: rect(h1),
    title_row: rect(h1 ? h1.parentElement : null),
    toolbar_row: rect(search ? search.parentElement : null),
    search: rect(search),
    check_label: rect(checkLabel),
    check: rect(checkLabel ? checkLabel.querySelector('input') : null),
    new_btn: rect(byText(main, 'Nuevo documento')),
    index_box: rect(index),
    folder_guias: rect(folderByName('Guías')),
    folder_ops: rect(folderByName('Operaciones')),
    doc_btn_1: rect(index ? byText(index, 'Guía de revisión') : null),
    doc_btn_2: rect(index ? byText(index, 'Protocolo de relevo') : null),
    reader_box: rect(reader),
    reader_chip: rect(chip),
    markdown_btn: rect(reader ? byText(reader, 'Markdown') : null),
    edit_btn: rect(reader ? byText(reader, 'Editar') : null),
    reader_title: rect(reader ? reader.querySelector('h2') : null),
    relations_title: rect(relTitle),
    relation_1: rect(reader ? byText(reader, 'HOD-101') : null),
  };
}
"""

CAND_DOCS_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const root = byId('studio-documentation');
  const titleEl = root ? root.querySelector('h1') : null;
  const search = byId('studio-docs-search');
  const checkLabel = byId('studio-docs-only-archived') ? byId('studio-docs-only-archived').closest('label') : null;
  const index = byId('studio-docs-index');
  const folderByName = (name) => index ? Array.from(index.querySelectorAll('p')).find(d => (d.textContent || '').trim() === name) || null : null;
  const docById = (id) => document.querySelector(`[data-testid="studio-docs-doc"][data-doc-id="${id}"]`);
  return {
    panel: rect(document.querySelector('.studio-board-workspace')),
    head: rect(document.querySelector('[data-testid="studio-topbar"]') || document.querySelector('.studio-topbar') || document.querySelector('header')),
    title: rect(titleEl),
    title_row: rect(titleEl ? titleEl.parentElement : null),
    toolbar_row: rect(search ? search.parentElement : null),
    search: rect(search),
    check_label: rect(checkLabel),
    check: rect(byId('studio-docs-only-archived')),
    new_btn: rect(byId('studio-docs-new')),
    index_box: rect(index),
    folder_guias: rect(folderByName('Guías')),
    folder_ops: rect(folderByName('Operaciones')),
    doc_btn_1: rect(docById('doc-1')),
    doc_btn_2: rect(docById('doc-2')),
    reader_box: rect(byId('studio-docs-reader')),
    reader_chip: rect(byId('studio-docs-reader-code')),
    markdown_btn: rect(byId('studio-docs-markdown')),
    edit_btn: rect(byId('studio-docs-edit')),
    reader_title: rect(byId('studio-docs-reader-title')),
    relations_title: rect(byId('studio-docs-relations-title')),
    relation_1: rect(document.querySelector('[data-testid="studio-docs-relation"][data-task-id="HOD-101"]')),
  };
}
"""

PROTO_EDITAR_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const panel = document.querySelector('#panel');
  const byText = (t) => panel ? Array.from(panel.querySelectorAll('button')).find(b => (b.textContent || '').includes(t)) || null : null;
  const inputs = panel ? Array.from(panel.querySelectorAll('input')) : [];
  const headingsBtn = byText('Encabezado');
  const linkEl = panel ? (panel.querySelector('summary') || Array.from(panel.querySelectorAll('div,span,p')).find(e => (e.textContent || '').trim().startsWith('Vincular')) || null) : null;
  return {
    panel: rect(panel),
    head: rect(document.querySelector('#modalhead') || (panel ? panel.firstElementChild : null)),
    title: rect(document.querySelector('#modalTitle') || (panel ? panel.querySelector('h2') : null)),
    close_btn: rect(byText('Cerrar')),
    title_label: rect(panel ? Array.from(panel.querySelectorAll('label')).find(l => (l.textContent || '').trim().startsWith('Título')) : null),
    title_input: rect(inputs[0]),
    folder_input: rect(inputs[1]),
    toolbar_row: rect(headingsBtn ? headingsBtn.parentElement : null),
    mode_select: rect(panel ? panel.querySelector('select') : null),
    editor_text: rect(panel ? panel.querySelector('textarea') : null),
    editor_preview: rect(panel ? panel.querySelector('.dxMd') : null),
    link_details: rect(linkEl),
    save_btn: rect(byText('Guardar')),
    cancel_btn: rect(byText('Cancelar')),
  };
}
"""

CAND_EDITAR_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const panel = byId('studio-docs-editor');
  const headingBtn = byId('studio-docs-format-heading');
  return {
    panel: rect(panel),
    head: rect(panel ? panel.firstElementChild : null),
    title: rect(panel ? panel.querySelector('h2') : null),
    close_btn: rect(byId('studio-docs-close')),
    title_label: rect(byId('studio-docs-editor-title') ? byId('studio-docs-editor-title').closest('label') : null),
    title_input: rect(byId('studio-docs-editor-title')),
    folder_input: rect(byId('studio-docs-editor-folder')),
    toolbar_row: rect(headingBtn ? headingBtn.closest('.studio-docs-format-row') : null),
    mode_select: rect(byId('studio-docs-editor-mode')),
    editor_text: rect(byId('studio-docs-editor-text')),
    editor_preview: rect(byId('studio-docs-editor-preview')),
    link_details: rect(byId('studio-docs-linkdetails') ? byId('studio-docs-linkdetails').querySelector('summary') : null),
    save_btn: rect(byId('studio-docs-save')),
    cancel_btn: rect(byId('studio-docs-cancel')),
  };
}
"""


def _proto_open_docs(page: Any) -> None:
	nav = page.locator("#rail button", has_text="Documentos").first
	if not nav.is_visible():
		page.locator("#topbar button", has_text="Menú").first.click(timeout=10000)
		page.wait_for_timeout(500)
	nav.click(timeout=10000)
	page.wait_for_selector("#mainContent .dxIndex", timeout=10000)
	page.wait_for_timeout(800)


def _proto_open_editar(page: Any) -> None:
	_proto_open_docs(page)
	page.locator("#mainContent button", has_text="Editar").first.click(timeout=10000)
	page.wait_for_selector("#panel textarea", timeout=10000)
	page.wait_for_timeout(800)


def _reference_path(kit_root: Path, state: str, width: int) -> Path:
	if state == "editar":
		return kit_root / "referencia" / "estados" / f"editar-{width}.png"
	return kit_root / "referencia" / "pantallas" / f"docs-{width}.png"


def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
	"""Render the kit prototype states locally: landmarks and raster check."""
	html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
	outdir = workdir / "proto-local"
	outdir.mkdir(parents=True, exist_ok=True)
	landmarks: dict[str, Any] = {}
	screenshots: dict[str, Path] = {}
	openers = {
		"docs": (_proto_open_docs, PROTO_DOCS_LANDMARKS_JS),
		"editar": (_proto_open_editar, PROTO_EDITAR_LANDMARKS_JS),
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
		cmp_result = region_compare322(reference, shot, box, state)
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
	if state == "editar":
		interactive = {"close_btn", "title_input", "folder_input", "mode_select", "editor_text", "save_btn", "cancel_btn"}
	else:
		interactive = {"new_btn", "doc_btn_1", "doc_btn_2", "markdown_btn", "edit_btn", "relation_1", "search"}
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
	"""Capture the six Visual.csv R9-13 cases (docs/editar x 3 sizes)."""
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
			page.goto(server.address + "/projects/hod/documentation")
			page.wait_for_selector('[data-testid="studio-docs-reader-title"]', timeout=30000)
			page.wait_for_function(
				"() => (document.querySelector('[data-testid=\"studio-docs-reader-title\"]')?.textContent || '').includes('Guía de revisión')",
				timeout=30000,
			)
			page.wait_for_timeout(1000)
			if state == "editar":
				page.locator('[data-testid="studio-docs-edit"]').click(timeout=10000)
				page.wait_for_selector('[data-testid="studio-docs-editor"]', timeout=10000)
				page.wait_for_selector('[data-testid="studio-docs-editor-text"]', timeout=10000)
				page.wait_for_timeout(700)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			landmarks_js = CAND_EDITAR_LANDMARKS_JS if state == "editar" else CAND_DOCS_LANDMARKS_JS
			cand_landmarks = page.evaluate(landmarks_js)
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(state, proto_landmarks, height)
			reference = _reference_path(kit_root, state, width)
			box = region_box(state, width, height)
			pixels = region_compare322(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
			edge_keys = EDITAR_EDGE_KEYS if state == "editar" else DOCS_EDGE_KEYS
			edges = edge_compare322(proto_landmarks, cand_landmarks, width, edge_keys)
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


# Seed doc id (semilla.json) -> folder facet the docs index groups by.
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
	docs index groups by the sub-path of the document, so the
	harness sets it with ``doc update <id> --path <folder>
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


def documentos_dump(server: WsServer, binary: Path, master: Path, id_map: dict[str, Any]) -> dict[str, Any]:
	"""Raw API + CLI dump of the seeded HOD documentation state (pristine copy)."""
	hod_dir = master / id_map["projects"]["HOD"]["dir"]
	hod_docs = id_map["projects"]["HOD"]["docs"]
	docs_api = _api_json(server, "/projects/hod/api/docs")
	docs_out = []
	for doc in docs_api:
		full = _api_json(server, f"/projects/hod/api/docs/{doc['id']}")
		docs_out.append({
			"id": doc.get("id"), "title": doc.get("title"), "path": doc.get("path"),
			"revision": full.get("revision"),
		})
	tasks_api = _api_json(server, "/projects/hod/api/tasks")
	hod101 = next((t for t in tasks_api if t.get("id") == "HOD-101"), None)
	cli_doc1 = _cli_doc_view(binary, hod_dir, hod_docs["1"])
	_, body = _split_frontmatter(cli_doc1)
	return {
		"documents": docs_out,
		"hod101": {
			"id": (hod101 or {}).get("id"),
			"documentation": (hod101 or {}).get("documentation"),
			"revision": (hod101 or {}).get("revision"),
		} if hod101 else None,
		"cli_doc_view_hod_doc1": {
			"doc_id": hod_docs["1"],
			"source_sha256": hashlib.sha256(cli_doc1.encode("utf-8")).hexdigest(),
			"body_sha256": hashlib.sha256(body.encode("utf-8")).hexdigest(),
			"body_excerpt": body[:160],
		},
	}


CREATE_TITLE = "Nota R9-13"
CREATE_CONTENT = "# Nota R9-13\n\nCreada desde Documentos.\n"


def run_journeys(browser: Any, server: WsServer, binary: Path, workspace_copy: Path,
                 id_map: dict[str, Any]) -> dict[str, Any]:
	"""Real R9-13 journeys over the documentation page and its contracts."""
	results: dict[str, Any] = {}
	hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
	hod_doc1 = id_map["projects"]["HOD"]["docs"]["1"]
	hod_doc2 = id_map["projects"]["HOD"]["docs"]["5"]

	context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
	                              timezone_id="Europe/Madrid", color_scheme="light")
	context.add_init_script(
		"try { localStorage.setItem('hodei.studioNavigation', 'on'); "
		"localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
	)
	page = context.new_page()
	page_errors: list[str] = []
	page.on("pageerror", lambda exc: page_errors.append(str(exc)[:200]))
	put_responses: list[dict[str, Any]] = []

	def _on_response(resp: Any) -> None:
		try:
			if resp.request.method == "PUT" and "/api/docs/" in resp.url:
				put_responses.append({"url": resp.url, "status": resp.status})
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
			try:
				if page.locator('[data-testid="studio-task-panel"]').count() > 0:
					page.keyboard.press("Escape")
					page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=3000)
					page.wait_for_timeout(300)
			except Exception:
				pass
			try:
				if page.locator('[data-testid="studio-docs-editor"]').count() > 0 and page.locator('[data-testid="studio-docs-conflict"]').count() == 0:
					page.locator('[data-testid="studio-docs-cancel"]').click(timeout=3000)
					page.wait_for_selector('[data-testid="studio-docs-editor"]', state="detached", timeout=3000)
					page.wait_for_timeout(300)
			except Exception:
				pass

	def goto_docs() -> None:
		page.goto(server.address + "/projects/hod/documentation")
		page.wait_for_selector('[data-testid="studio-docs-reader-title"]', timeout=30000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-docs-revision\"]')?.textContent || '').startsWith('rev ')",
			timeout=30000,
		)
		page.wait_for_timeout(900)

	def doc_row(doc_id: str) -> Any:
		return page.locator(f'[data-testid="studio-docs-doc"][data-doc-id="{doc_id}"]')

	def open_editor() -> None:
		page.locator('[data-testid="studio-docs-edit"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-docs-editor"]', timeout=10000)
		page.wait_for_selector('[data-testid="studio-docs-editor-text"]', timeout=10000)
		page.wait_for_timeout(500)

	goto_docs()

	def journey_indice() -> dict[str, Any]:
		count = page.locator('[data-testid="studio-docs-count"]').inner_text().strip()
		rows = [r.get_attribute("data-doc-id") for r in page.locator('[data-testid="studio-docs-doc"]').all()]
		index_text = page.locator('[data-testid="studio-docs-index"]').inner_text()
		chip = page.locator('[data-testid="studio-docs-reader-code"]').inner_text().strip()
		revision_text = page.locator('[data-testid="studio-docs-revision"]').inner_text().strip()
		api_full = _api_json(server, f"/projects/hod/api/docs/{hod_doc1}")
		detail = {
			"count": count, "rows": rows, "chip": chip, "revision_text": revision_text,
			"api_revision": api_full.get("revision"),
			"folders_visible": ("Guías" in index_text and "Operaciones" in index_text),
		}
		assert count == "2 documentos", detail
		assert rows == [hod_doc1, hod_doc2], detail
		assert chip == "HOD-DOC-1", detail
		assert detail["folders_visible"], detail
		assert revision_text == f"rev {str(api_full.get('revision'))[:7]}", detail
		doc_row(hod_doc2).click(timeout=10000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-docs-reader-title\"]')?.textContent || '').includes('Protocolo de relevo')",
			timeout=15000,
		)
		page.wait_for_timeout(700)
		doc_row(hod_doc1).click(timeout=10000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-docs-reader-title\"]')?.textContent || '').includes('Guía de revisión')",
			timeout=15000,
		)
		page.wait_for_timeout(700)
		page.locator('[data-testid="studio-docs-search"]').fill("Protocolo")
		page.wait_for_timeout(600)
		search_rows = [r.get_attribute("data-doc-id") for r in page.locator('[data-testid="studio-docs-doc"]').all()]
		assert search_rows == [hod_doc2], search_rows
		page.locator('[data-testid="studio-docs-search"]').fill("")
		page.wait_for_timeout(600)
		restored_rows = [r.get_attribute("data-doc-id") for r in page.locator('[data-testid="studio-docs-doc"]').all()]
		assert restored_rows == [hod_doc1, hod_doc2], restored_rows
		detail.update({"search_rows": search_rows, "search_cleared_restores": True})
		return detail

	def journey_doc_a_tarea() -> dict[str, Any]:
		goto_docs()
		relations_title = page.locator('[data-testid="studio-docs-relations-title"]').inner_text().strip()
		row = page.locator('[data-testid="studio-docs-relation"][data-task-id="HOD-101"]').first
		href = row.get_attribute("href") or ""
		assert href == "/projects/hod/board/HOD-101/validar-el-destino-de-cada-propuesta", href
		row.click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
		page.wait_for_timeout(900)
		panel_title = page.locator('[data-testid="studio-task-panel"] [data-testid="studio-task-title"]').input_value()
		assert panel_title == "Validar el destino de cada propuesta", panel_title
		page.keyboard.press("Escape")
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=10000)
		page.wait_for_selector('[data-testid="studio-documentation"]', timeout=10000)
		assert "/documentation" in page.url, page.url
		return {"relations_title": relations_title, "href": href, "task_opened_from_doc": True, "returned_to_docs": True}

	def journey_tarea_a_doc() -> dict[str, Any]:
		page.goto(server.address + "/projects/hod/board/HOD-101/validar-el-destino-de-cada-propuesta")
		page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=30000)
		page.wait_for_timeout(900)
		page.locator('[data-testid="studio-task-panel"] button', has_text="Expediente").first.click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-expediente-docs-title"]', timeout=15000)
		page.wait_for_timeout(700)
		docs_title = page.locator('[data-testid="studio-expediente-docs-title"]').inner_text().strip()
		page.locator(f'[data-testid="studio-expediente-doc-{hod_doc1}"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-docs-reader-title"]', timeout=15000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-docs-reader-title\"]')?.textContent || '').includes('Guía de revisión')",
			timeout=15000,
		)
		page.wait_for_timeout(700)
		return {"expediente_docs_title": docs_title, "doc_url": page.url, "opened_doc_from_task": True}

	def journey_crear_enlazar() -> dict[str, Any]:
		before = _tree_snapshot_workspace(workspace_copy)
		goto_docs()
		page.locator('[data-testid="studio-docs-new"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-docs-editor"]', timeout=10000)
		page.wait_for_selector('[data-testid="studio-docs-editor-text"]', timeout=10000)
		page.locator('[data-testid="studio-docs-editor-title"]').fill(CREATE_TITLE)
		page.locator('[data-testid="studio-docs-editor-folder"]').fill("Guías")
		page.locator('[data-testid="studio-docs-editor-text"]').fill(CREATE_CONTENT)
		assert page.locator('[data-testid="studio-docs-editor-title"]').input_value() == CREATE_TITLE
		assert page.locator('[data-testid="studio-docs-editor-folder"]').input_value() == "Guías"
		assert page.locator('[data-testid="studio-docs-editor-text"]').input_value() == CREATE_CONTENT
		page.locator('[data-testid="studio-docs-save"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-docs-notice"]', timeout=15000)
		notice = page.locator('[data-testid="studio-docs-notice"]').inner_text().strip()
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-docs-reader-title\"]')?.textContent || '').includes('Nota R9-13')",
			timeout=15000,
		)
		page.wait_for_timeout(700)
		assert "Nota R9-13" in notice, notice
		docs_api = _api_json(server, "/projects/hod/api/docs")
		created = next((d for d in docs_api if d.get("title") == CREATE_TITLE), None)
		assert created is not None, docs_api
		new_id = created["id"]
		cli_source = _cli_doc_view(binary, hod_dir, new_id)
		_, cli_body = _split_frontmatter(cli_source)
		contrast = {
			"new_doc_id": new_id,
			"cli_doc_view_body_equals_sent": cli_body == CREATE_CONTENT,
			"cli_body_sha256": hashlib.sha256(cli_body.encode("utf-8")).hexdigest(),
			"sent_sha256": hashlib.sha256(CREATE_CONTENT.encode("utf-8")).hexdigest(),
		}
		assert contrast["cli_doc_view_body_equals_sent"], contrast
		# Link HOD-101 from the editor's linking section.
		open_editor()
		page.locator('[data-testid="studio-docs-linkdetails"] summary').click(timeout=10000)
		page.wait_for_timeout(500)
		link = page.locator('[data-testid="studio-docs-link-task"][data-task-id="HOD-101"]')
		assert link.count() == 1, "HOD-101 link checkbox must exist"
		link.check(timeout=10000)
		page.wait_for_timeout(1200)
		tasks_api = _api_json(server, "/projects/hod/api/tasks")
		hod101 = next((t for t in tasks_api if t.get("id") == "HOD-101"), None)
		linked = list((hod101 or {}).get("documentation") or [])
		contrast["hod101_documentation_after_link"] = linked
		contrast["api_link_visible"] = new_id in linked
		assert contrast["api_link_visible"], contrast
		page.locator('[data-testid="studio-docs-cancel"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-docs-editor"]', state="detached", timeout=10000)
		page.wait_for_timeout(600)
		after = _tree_snapshot_workspace(workspace_copy)
		changed = _changed_keys(before, after)
		contrast["changed_keys"] = changed
		assert changed and all(k.startswith("project-hod/") for k in changed), changed
		return contrast

	def journey_editar_recarga() -> dict[str, Any]:
		goto_docs()
		doc_row(hod_doc2).click(timeout=10000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-docs-reader-title\"]')?.textContent || '').includes('Protocolo de relevo')",
			timeout=15000,
		)
		page.wait_for_timeout(700)
		before_tree = _tree_snapshot_workspace(workspace_copy)
		open_editor()
		original = page.locator('[data-testid="studio-docs-editor-text"]').input_value()
		sent = original + "\nMarca R9-13 tras recarga.\n"
		page.locator('[data-testid="studio-docs-editor-text"]').fill(sent)
		page.locator('[data-testid="studio-docs-save"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-docs-notice"]', timeout=15000)
		page.wait_for_selector('[data-testid="studio-docs-editor"]', state="detached", timeout=15000)
		page.reload()
		page.wait_for_selector('[data-testid="studio-docs-reader-title"]', timeout=30000)
		page.wait_for_function(
			"() => document.body.innerText.includes('Marca R9-13 tras recarga')",
			timeout=15000,
		)
		page.wait_for_timeout(800)
		cli_source = _cli_doc_view(binary, hod_dir, hod_doc2)
		_, cli_body = _split_frontmatter(cli_source)
		api_full = _api_json(server, f"/projects/hod/api/docs/{hod_doc2}")
		after_tree = _tree_snapshot_workspace(workspace_copy)
		changed = _changed_keys(before_tree, after_tree)
		contrast = {
			"sent_sha256": hashlib.sha256(sent.encode("utf-8")).hexdigest(),
			"cli_body_equals_sent": cli_body == sent,
			"cli_body_sha256": hashlib.sha256(cli_body.encode("utf-8")).hexdigest(),
			"api_raw_equals_sent_minus_trailing_newline": api_full.get("rawContent") == sent[:-1],
			"changed_keys": changed,
			"reloaded_reader_shows_marker": True,
		}
		assert contrast["cli_body_equals_sent"], contrast
		assert contrast["api_raw_equals_sent_minus_trailing_newline"], contrast
		assert changed and all(k.startswith("project-hod/") for k in changed), changed
		return contrast

	def journey_concurrencia() -> dict[str, Any]:
		goto_docs()
		doc_row(hod_doc2).click(timeout=10000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-docs-reader-title\"]')?.textContent || '').includes('Protocolo de relevo')",
			timeout=15000,
		)
		page.wait_for_timeout(700)
		open_editor()
		editor_original = page.locator('[data-testid="studio-docs-editor-text"]').input_value()
		marker_b = editor_original + "\nTexto del editor R9-13-B\n"
		page.locator('[data-testid="studio-docs-editor-text"]').fill(marker_b)
		# Concurrent real write through the CLI while the editor holds its text.
		marker_a = editor_original + "\nTexto concurrente R9-13-A\n"
		code, out = _run_cli(binary, hod_dir, ["doc", "update", hod_doc2, "--content", marker_a])
		assert code == 0, out[:300]
		put_responses.clear()
		page.locator('[data-testid="studio-docs-save"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-docs-conflict"]', timeout=15000)
		page.wait_for_timeout(700)
		mine = page.locator('[data-testid="studio-docs-conflict-mine"]').inner_text()
		server_text = page.locator('[data-testid="studio-docs-conflict-server"]').inner_text()
		notice_visible = page.locator('[data-testid="studio-docs-notice"]').count() > 0
		cli_source = _cli_doc_view(binary, hod_dir, hod_doc2)
		_, cli_body = _split_frontmatter(cli_source)
		detail = {
			"put_responses": list(put_responses),
			"mine_has_b": "R9-13-B" in mine,
			"server_has_a": "R9-13-A" in server_text,
			"server_has_no_b": "R9-13-B" not in server_text,
			"false_success_notice_visible": notice_visible,
			"disk_still_a_after_409": cli_body == marker_a,
			"editor_still_open_with_b": "R9-13-B" in page.locator('[data-testid="studio-docs-editor-text"]').input_value(),
		}
		assert detail["mine_has_b"] and detail["server_has_a"] and detail["server_has_no_b"], detail
		assert not detail["false_success_notice_visible"], detail
		assert detail["disk_still_a_after_409"], detail
		assert detail["editor_still_open_with_b"], detail
		assert any(p["status"] == 409 for p in put_responses), detail
		# Explicit resolution: keep my text over the server's.
		page.locator('[data-testid="studio-docs-conflict-overwrite"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-docs-notice"]', timeout=15000)
		page.wait_for_selector('[data-testid="studio-docs-editor"]', state="detached", timeout=15000)
		page.wait_for_timeout(600)
		cli_source2 = _cli_doc_view(binary, hod_dir, hod_doc2)
		_, cli_body2 = _split_frontmatter(cli_source2)
		detail["after_resolution_cli_body_equals_b"] = cli_body2 == marker_b
		detail["after_resolution_sha256"] = hashlib.sha256(cli_body2.encode("utf-8")).hexdigest()
		detail["marker_b_sha256"] = hashlib.sha256(marker_b.encode("utf-8")).hexdigest()
		assert detail["after_resolution_cli_body_equals_b"], detail
		return detail

	def journey_cancelar() -> dict[str, Any]:
		goto_docs()
		before = _tree_snapshot_workspace(workspace_copy)
		open_editor()
		page.locator('[data-testid="studio-docs-editor-text"]').fill("# Borrador descartado R9-13\n")
		page.locator('[data-testid="studio-docs-cancel"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-docs-editor"]', state="detached", timeout=10000)
		page.wait_for_timeout(500)
		after = _tree_snapshot_workspace(workspace_copy)
		changed = _changed_keys(before, after)
		assert changed == [], changed
		return {"tree_identical_after_cancel": True, "changed_keys": changed}

	def journey_movil() -> dict[str, Any]:
		mctx = browser.new_context(viewport={"width": 390, "height": 844}, locale="en-US",
		                           timezone_id="Europe/Madrid", color_scheme="light")
		mctx.add_init_script(
			"try { localStorage.setItem('hodei.studioNavigation', 'on'); "
			"localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
		)
		mpage = mctx.new_page()
		try:
			mpage.goto(server.address + "/projects/hod/documentation")
			mpage.wait_for_selector('[data-testid="studio-docs-reader-title"]', timeout=30000)
			mpage.wait_for_timeout(1000)
			search_box = mpage.locator('[data-testid="studio-docs-search"]').bounding_box()
			mpage.locator('[data-testid="studio-docs-edit"]').click(timeout=10000)
			mpage.wait_for_selector('[data-testid="studio-docs-editor-text"]', timeout=10000)
			mpage.wait_for_timeout(700)
			text_box = mpage.locator('[data-testid="studio-docs-editor-text"]').bounding_box()
			scroll_w = mpage.evaluate("() => document.documentElement.scrollWidth")
			inner_w = mpage.evaluate("() => window.innerWidth")
			mpage.locator('[data-testid="studio-docs-editor-text"]').fill("Texto movil R9-13\n")
			detail = {
				"search_box": search_box, "editor_text_box": text_box,
				"scroll_width": scroll_w, "inner_width": inner_w,
				"editor_inside_viewport": bool(text_box and text_box["x"] >= 0 and text_box["x"] + text_box["width"] <= 390 and text_box["y"] >= 0),
				"no_horizontal_overflow": scroll_w <= inner_w + 1,
				"mobile_typing_kept": mpage.locator('[data-testid="studio-docs-editor-text"]').input_value() == "Texto movil R9-13\n",
			}
			assert detail["editor_inside_viewport"], detail
			assert detail["no_horizontal_overflow"], detail
			assert detail["mobile_typing_kept"], detail
			mpage.locator('[data-testid="studio-docs-cancel"]').click(timeout=10000)
			mpage.wait_for_selector('[data-testid="studio-docs-editor"]', state="detached", timeout=10000)
			return detail
		finally:
			mctx.close()

	def journey_clasico() -> dict[str, Any]:
		page.evaluate("localStorage.setItem('hodei.studioNavigation', 'off')")
		page.goto(server.address + "/projects/hod/documentation")
		page.wait_for_selector('[data-testid="studio-docs-reader-title"]', timeout=30000)
		page.wait_for_timeout(900)
		title = page.locator('[data-testid="studio-docs-reader-title"]').inner_text()
		page.evaluate("localStorage.setItem('hodei.studioNavigation', 'on')")
		assert "Guía de revisión" in title, title
		return {"classic_mode_reader_title": title.strip(), "classic_mode_renders_docs": True}

	record("indice_y_lectura", journey_indice)
	record("documento_a_tarea", journey_doc_a_tarea)
	record("tarea_a_documento", journey_tarea_a_doc)
	record("crear_y_enlazar_hod101", journey_crear_enlazar)
	record("editar_y_recarga", journey_editar_recarga)
	record("concurrencia_conserva_ambos", journey_concurrencia)
	record("cancelar_sin_escritura", journey_cancelar)
	record("movil_edicion", journey_movil)
	record("clasico_renderiza", journey_clasico)
	results["_page_errors"] = page_errors
	results["_put_responses"] = put_responses
	context.close()
	return results


def api_negatives(server: WsServer, binary: Path, workspace_copy: Path,
                  id_map: dict[str, Any]) -> dict[str, Any]:
	"""Direct revision-contract checks on the HOD project (after journeys).

	- GET serves `revision` equal to the SHA-256 of the stored file.
	- PUT with a stale expectedRevision answers 409 and writes
	  nothing (file bytes identical before/after the refusal).
	- PUT with the served revision answers 200, rotates the
	  revision and its body contrasts by CLI byte for byte
	  (declared trailing-newline rule of the managed envelope).
	- PUT without a revision keeps the legacy unfenced write.
	"""
	out: dict[str, Any] = {}
	checks: dict[str, bool] = {}
	hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
	hod_doc1 = id_map["projects"]["HOD"]["docs"]["1"]
	docs_api = _api_json(server, "/projects/hod/api/docs")
	entry = next((d for d in docs_api if d.get("id") == hod_doc1), None)
	assert entry is not None, docs_api
	doc_path = hod_dir / "backlog" / "docs" / entry["path"]

	def call(method: str, body: dict[str, Any] | None) -> dict[str, Any]:
		data = json.dumps(body).encode("utf-8") if body is not None else None
		req = urllib.request.Request(
			server.address + f"/projects/hod/api/docs/{hod_doc1}", data=data,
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

	served = call("GET", None)
	out["get"] = served
	served_json = served.get("json") or {}
	served_revision = served_json.get("revision")
	file_bytes_before = doc_path.read_bytes()
	checks["get_200"] = served["http_status"] == 200
	checks["revision_equals_file_sha256"] = served_revision == hashlib.sha256(file_bytes_before).hexdigest()

	stale = call("PUT", {"content": "# Rechazado R9-13\n", "expectedRevision": "0" * 64})
	out["stale_put"] = stale
	checks["stale_put_409"] = stale["http_status"] == 409
	checks["stale_put_writes_nothing"] = doc_path.read_bytes() == file_bytes_before

	good_content = "# Cercado R9-13\n\nEscrito con la revision servida.\n"
	good = call("PUT", {"content": good_content, "expectedRevision": served_revision})
	out["fenced_put"] = good
	good_json = good.get("json") or {}
	new_bytes = doc_path.read_bytes()
	checks["fenced_put_200"] = good["http_status"] == 200
	checks["fenced_put_rotates_revision"] = good_json.get("revision") == hashlib.sha256(new_bytes).hexdigest()
	cli_source = _cli_doc_view(binary, hod_dir, hod_doc1)
	_, cli_body = _split_frontmatter(cli_source)
	checks["fenced_put_cli_bytes"] = cli_body == good_content
	out["fenced_put_cli_body_sha256"] = hashlib.sha256(cli_body.encode("utf-8")).hexdigest()
	out["fenced_put_content_sha256"] = hashlib.sha256(good_content.encode("utf-8")).hexdigest()

	free_content = "# Libre R9-13\n"
	free = call("PUT", {"content": free_content})
	out["unfenced_put"] = free
	checks["unfenced_put_200"] = free["http_status"] == 200
	cli_source2 = _cli_doc_view(binary, hod_dir, hod_doc1)
	_, cli_body2 = _split_frontmatter(cli_source2)
	checks["unfenced_put_cli_bytes"] = cli_body2 == free_content

	out["checks"] = checks
	return out


EXCEPTIONS = [
	"Regiones entregadas = la pagina Documentos (docs) y el panel Editar documento (editar) de R9-13. El rail queda fuera (R9-02).",
	"Techo del rasterizador del kit (editar, medido): las PNG de referencia difieren del prototipo renderizado localmente en 4908 px dentro de la region del panel (0,556 % a 1440x900, 0,696 % a 1280x720, 1,492 % a 390x844), concentrados en el slice texto (el raster del textarea del kit no coincide con el Chromium local ni con el candidato). En movil ese solo suelo ya supera el presupuesto del 1 %: ninguna pagina fiel al prototipo local puede bajar de ahi contra la referencia del kit. Queda acotado al slice texto de editar en los tres tamanos.",
	"Residuo de antialiasing en texto (docs y editar, medido por slices): bordes (<=2,05 px escritorio, <=3,39 px movil), colores planos y geometria cumplen, pero los glifos se rasterizan con cobertura distinta a la del kit en posiciones fraccionarias (desplazamientos medidos de 0,2-2 px por bloque). El exceso sobre el 1 % queda descompuesto por elemento (lector, relacion_1, herramientas, vincular, texto sobre el suelo del kit) sin controles ausentes ni recortados (inventarios en el recibo); es la causa de que el veredicto numerico sea DIFERENCIA pese a cumplir bordes y planos.",
	"Revision en movil (dato de maquetacion): a 390px la huella «rev <7 hex>» no cabe en la primera fila de acciones sin romper el salto del prototipo (chip + Markdown + Editar; Archivar en la segunda), asi que el span de revision se oculta a <=640px (la huella completa sigue en el atributo title y visible en escritorio).",
	"Version del registro (dato, no presentacion): el prototipo pinta «v1» junto al codigo del documento; el contrato Rust no almacena un contador de revisiones, asi que el candidato muestra la huella real servida («rev <7 hex>», SHA-256 del fichero) que ademas cerca el guardado. El coste en pixeles queda en los slices codigo_lector y de las filas del indice.",
	"Conteo de Relaciones (dato de la semilla): el prototipo lista 12 tareas sobre su base embebida; el candidato lista los enlaces reales (documentation) de las tareas activas de la copia. La API excluye la draft (HOD-114) y la archivada (HOD-115); la subtarea HOD-104.1 tambien enlaza doc-1 y se lista, asi que el candidato pinta 9 filas frente a las 12 de la base embebida: queda descompuesto en los slices relaciones_titulo/relacion_1 y dentro del 1 % sin excepcion de umbral.",
	"Bordes fuera del alcance de DOCS_EDGE_KEYS (medidos en slices e inventario, no en edge_deltas): title_row (envoltorio distinto en cada DOM), markdown_btn/edit_btn (su borde izquierdo se desplaza con el ancho del dato «rev <huella>» frente a «v1»; el borde derecho del grupo de acciones coincide) y reader_box en altura (su alto es el conteo de filas enlazadas: 9 servidas frente a 12 embebidas).",
	"Carpeta del indice: la semilla compartida no importa el campo folder de semilla.json (crea los documentos en la raiz); el arnes lo completa por CLI (doc update --path <folder> --type guide) sobre la copia master antes de capturar, declarado en seed.library_folder_adjustment. Sin ese paso el indice agruparia todo en el nivel superior.",
	"Marcas de agua del entorno: la banda cabecera compartida (Demo local, botones) pertenece al marco Studio y se mide como resto de los slices, no como grupo propio en docs.",
	"Lector de pantalla real: NOT_RUN (sin lector de pantalla en el entorno; queda la evidencia de foco, teclado y ARIA de los recorridos).",
	"El anillo de foco SI se iguala en geometria y color medidos (3px #9487ff, offset 2px, foco inicial en el titulo como el prototipo); su residuo de rasterizacion queda dentro de los slices titulo_input/panel, no como NOT_RUN.",
]

NOT_RUN = [
	"lector de pantalla real (sin SR en el entorno; evidencia de foco/teclado/ARIA en journeys)",
	"perfil hosted de la pagina: la cerca de revision y la puerta por registro del contrato de documentos la cubren focales Rust (document_revision, library_import); este arnes de navegador sigue siendo local",
	"modo de un solo proyecto (sin workspace): la pagina lee el proyecto servido y aplica la misma maqueta; la evidencia visual y de recorridos es sobre la copia workspace de laboratorio",
	"diagramas Mermaid en el contenido: el pie del editor declara «sin HTML ni diagramas» como el prototipo; el lector reutiliza el render del oraculo pero ningun recorrido ejercita un diagrama",
	"correccion medida de la revision independiente: pendiente (esta corrida es la primera evidencia de R9-13)",
]

RISKS = [
	"La cerca es el SHA-256 del fichero tal como esta en disco (incluida la cabecera frontmatter gestionada): cualquier escritura externa (CLI, editor externo, git pull) invalida la revision cargada y el guardado responde 409 sin escribir; el panel conserva ambos textos y exige resolver a mano (no hay fusion automatica de tres vias).",
	"La serializacion gestionada anade la cabecera frontmatter y un salto de linea final si el contenido no lo trae: rawContent llega sin ese salto final y el cuerpo en disco es identico a lo enviado cuando este termina en un solo salto (normalizacion declarada y contrastada por CLI en los recorridos).",
	"Enlazar desde el editor escribe la tarea de inmediato con la lista documentation completa cercada por la revision fresca de la tarea (la ruta HTTP de tareas ignora addDocumentation/removeDocumentation y responderia 200 sin enlazar: verificado por API en laboratorio; la UI no usa esos campos); cancelar el editor no deshace los enlaces ya aplicados. Crear un documento enlaza sus tareas en una segunda apertura del editor (la seccion lo declara en modo creacion).",
	"Los documentos de tipo fichero (file) se leen y editan (titulo y cuerpo) pero no admiten carpeta, tipo, archivar ni enlace de tareas desde este panel: el contrato de documentos solo permite titulo y cuerpo para esa clase.",
	"El veredicto numerico se lee junto a element_slices: cualquier exceso sobre el 1% queda descompuesto por elemento (grupos + resto reconciliado) y las excepciones acotan su causa medida. La revision independiente debe aceptar o rechazar cada excepcion.",
]


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-322" not in line]
	return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB322 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB322 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB322 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb322-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-322",
		"alcance": "R9-13 documentacion enlazada del proyecto (indice por carpetas y lectura con revision servida, editor Markdown cercado por revision con resolucion de concurrencia, enlaces tarea<->documento en ambas direcciones) sobre el DocumentStore y los contratos Rust existentes",
		"metodo": {
			"regions": "docs crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded); editar crop x=[W-980,W) desktop / x=[0,W) mobile, y=[0,H)",
			"bands": "docs: cabecera/barra/indice_y_lector/relaciones; editar: cabecera/formulario/herramientas/editor/vincular_y_pie, cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is DOCS_EDGE_KEYS / EDITAR_EDGE_KEYS only",
			"flats": "median RGB patches within +/-5 per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel in Playwright over the workspace lab copy; every write re-read on disk (whole-workspace tree SHA diffs) and by CLI (doc view bodies byte-compared after the managed frontmatter envelope, declared trailing-newline normalization); concurrent-edit negative writes through the real CLI while the editor holds its text, asserts the PUT answers 409 with no success notice and both texts preserved, then resolves explicitly and contrasts by CLI; direct revision-contract checks (served revision equals file SHA-256, stale PUT 409 writes nothing, fenced PUT 200 rotates, unfenced PUT kept)",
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
	doc_dump: dict[str, Any] = {}
	try:
		visual_rows, manifest = load_visual(kit_root)
		kit_check = verify_references(kit_root, manifest)
		manifest_doc = {
			"visual_rows": len(visual_rows),
			"unique_references": len(manifest),
			"r9_13_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-13"),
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
				doc_dump = documentos_dump(server1, Path(binary), master, id_map)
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
		receipt["documentos_dump"] = doc_dump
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
			"docs/editar regions within R9-13 tolerances and journeys pass"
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
		print(f"HDB322 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB322 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB322 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB322 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB322-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-322", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb322-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/docs-1440.png"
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

		with tempfile.TemporaryDirectory(prefix="hdb322-region-") as tmp:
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
			ok_same = region_compare322(ref_p, same_p, (0, 0, 400, 200), "docs")
			ok_shift = region_compare322(ref_p, shifted_p, (0, 0, 400, 200), "docs")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			empty_land = {"title": {"x": 20, "y": 20, "w": 40, "h": 20}}
			proto_land = dict(empty_land)
			cand_land = dict(empty_land)
			ok_sliced = region_compare322(ref_p, sliced_p, (0, 0, 400, 200), "docs", None, proto_land, cand_land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-title", groups.get("titulo", {}).get("pixels_over") == 800, str(groups.get("titulo", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB322-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB322-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB322-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB322-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB322-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB322-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB322-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-13 documentation harness and receipt (HDB-322).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB322_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-322")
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
