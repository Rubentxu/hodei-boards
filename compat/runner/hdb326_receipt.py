#!/usr/bin/env python3
"""R9-14 decisions harness and receipt (HDB-326).

Extends the R9 harness family (``hdb325_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the two delivered R9-14 surfaces — the
Decisiones page (adr: index, highlighted served status, sectioned
body, linked tasks and provenance) and its review panel
(sustituir: accept/reject/reopen/supersede over the existing
``PUT /api/decisions/{id}`` contract) — over the workspace lab
copy. Journeys accept one proposed decision and reject another
with a recorded reason, substitute the seeded accepted decision
and walk its provenance in both directions, then prove the
supersession-cycle negative: closing the chain answers 400, writes
nothing, and the panel shows the real refusal. A tenth journey
proves the concurrent-edit negative of the HDB-326 fence: a legacy
PUT between opening the panel and confirming answers 409 in the
panel, writes nothing, and preserves both texts. Every mutation is
contrasted by CLI (``decision view``), by API re-read and by page
reload; disk diffs prove only the decided file changed.

Exit-code contract (no false successes), mirroring HDB-325:

- ``0`` — harness integrity holds (references verify, seed/CLI
  agrees, both capture runs agree, journeys executed, negatives
  detected). The product verdict lives in the receipt;
  ``--strict-product`` also exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):
adr and sustituir share the content crop ``x=[234,W)`` desktop /
``x=[0,W)`` mobile, ``y=[0,H)`` (rail R9-02 excluded; the review
panel and the dimmed page behind it both live inside the crop).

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

STATES = ["adr", "sustituir"]
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
PANEL_WIDTH = 980
RAIL_WIDTH = 234


def region_box(state: str, width: int, height: int) -> tuple[int, int, int, int]:
    """Delivered region (x0, y0, x1, y1) for a state at a viewport size."""
    # adr and sustituir share the content crop; the rail belongs to R9-02.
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
    if state == "sustituir":
        head_bottom = _rect_bottom(landmarks.get("head"), 68)
        cand_top = _band_int(landmarks, "candidate_select", head_bottom + 120)
        note_top = _band_int(landmarks, "note", cand_top + 90)
        confirm_top = _band_int(landmarks, "confirm_btn", note_top + 90)
        return [
            ("cabecera", 0, head_bottom),
            ("panel", head_bottom, cand_top),
            ("formulario", cand_top, confirm_top),
            ("confirmar", confirm_top, height),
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
    if state == "sustituir":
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
    if state == "sustituir":
        groups = [
            ("titulo_panel", _one(proto, "title"), _one(cand, "title")),
            ("cerrar", _one(proto, "close_btn"), _one(cand, "close_btn")),
            ("titulo_revision", _one(proto, "review_title"), _one(cand, "review_title")),
            ("transicion", _one(proto, "transition"), _one(cand, "transition")),
            ("sustituye_select", _one(proto, "candidate_select"), _one(cand, "candidate_select")),
            ("aviso_sin_candidata", _one(proto, "no_candidate"), _one(cand, "no_candidate")),
            ("motivo", _one(proto, "note"), _one(cand, "note")),
            ("confirmar", _one(proto, "confirm_btn"), _one(cand, "confirm_btn")),
            ("panel", _one(proto, "panel"), _one(cand, "panel")),
            (
                "fondo",
                _one(proto, "page_title") + _one(proto, "index_box") + _one(proto, "reader_box"),
                _one(cand, "page_title") + _one(cand, "index_box") + _one(cand, "reader_box"),
            ),
        ]
        return [(name, [r for r in rects if r], [r for r in cand_rects if r]) for name, rects, cand_rects in groups]
    groups = [
        ("titulo", _one(proto, "title"), _one(cand, "title")),
        ("buscador", _one(proto, "search"), _one(cand, "search")),
        ("estado_select", _one(proto, "status_select"), _one(cand, "status_select")),
        ("nuevo", _one(proto, "new_btn"), _one(cand, "new_btn")),
        ("decision_1", _one(proto, "doc_btn_1"), _one(cand, "doc_btn_1")),
        ("indice", _one(proto, "index_box"), _one(cand, "index_box")),
        ("codigo_lector", _one(proto, "reader_chip"), _one(cand, "reader_chip")),
        ("estado_lector", _one(proto, "reader_status"), _one(cand, "reader_status")),
        ("acciones_lector", _one(proto, "markdown_btn"), _one(cand, "markdown_btn")),
        ("boton_sustituir", _one(proto, "substitute_btn"), _one(cand, "substitute_btn")),
        ("titulo_lector", _one(proto, "reader_title"), _one(cand, "reader_title")),
        ("cuerpo", _one(proto, "body_box"), _one(cand, "body_box")),
        ("relacion_1", _one(proto, "relation_1"), _one(cand, "relation_1")),
        ("relacion_2", _one(proto, "relation_2"), _one(cand, "relation_2")),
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


def region_compare326(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str = "adr",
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
# title_row/markdown_btn/reader_box/body_box stay out of the edge scope:
# the proto row wrapper and the reader action buttons shift with the
# served date datum in place of the prototype version counter, and
# the reader/body heights are the linked-rows datum; all are measured
# in slices.
ADR_EDGE_KEYS = (
    "title", "toolbar_row", "search", "status_select", "new_btn",
    "index_box", "doc_btn_1", "reader_chip", "reader_status",
    "substitute_btn", "reader_title",
    "relations_title", "relation_1",
)

SUSTITUIR_EDGE_KEYS = (
    "panel", "head", "close_btn", "review_title", "transition",
    "candidate_select", "no_candidate", "note", "confirm_btn",
)

def edge_compare326(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


PROTO_ADR_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const ws = document.querySelector('#workspace') || document.body;
  const main = document.querySelector('#mainContent') || ws;
  const byText = (root, t, sel='button') => Array.from(root.querySelectorAll(sel)).find(e => (e.textContent || '').includes(t)) || null;
  const h1 = ws.querySelector('h1');
  const search = main.querySelector('input[placeholder*="Buscar en decisiones"]');
  const checkLabel = Array.from(main.querySelectorAll('label')).find(l => (l.textContent || '').includes('Solo archivo')) || null;
  const index = main.querySelector('.dxIndex');
  const reader = main.querySelector('.dxReader');
  const relCand = reader ? Array.from(reader.querySelectorAll('*')).filter(e => (e.textContent || '').trim().startsWith('Relaciones')) : [];
  const relTitle = relCand.length ? relCand.reduce((a, b) => ((a.textContent || '').length <= (b.textContent || '').length ? a : b)) : null;
  const chip = reader ? (reader.querySelector('.pill') || reader.querySelector('span')) : null;
  const statusEl = reader ? reader.querySelector('b') : null;
  return {
    panel: rect(document.querySelector('.studio-board-workspace')),
    head: rect(document.querySelector('#topbar')),
    title: rect(h1),
    title_row: rect(h1 ? h1.parentElement : null),
    toolbar_row: rect(search ? search.parentElement : null),
    search: rect(search),
    status_select: rect(main.querySelector('select[aria-label="Estado de decisión"]')),
    check_label: rect(checkLabel),
    check: rect(checkLabel ? checkLabel.querySelector('input') : null),
    new_btn: rect(byText(main, 'Nueva decisión')),
    index_box: rect(index),
    doc_btn_1: rect(index ? byText(index, 'ADR') : null),
    reader_box: rect(reader),
    reader_chip: rect(chip),
    reader_status: rect(statusEl),
    markdown_btn: rect(reader ? byText(reader, 'Markdown') : null),
    edit_btn: rect(reader ? byText(reader, 'Editar') : null),
    substitute_btn: rect(reader ? byText(reader, 'Sustituir por otra decisión') : null),
    reader_title: rect(reader ? reader.querySelector('h2') : null),
    body_box: rect(reader ? reader.querySelector('.dxMd') : null),
    relations_title: rect(relTitle),
    relation_1: rect(reader ? byText(reader, 'HOD-101') : null),
    relation_2: rect(reader ? byText(reader, 'HOD-DOC-1') : null),
  };
}
"""

CAND_ADR_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const root = byId('studio-decisions');
  const titleEl = root ? root.querySelector('h1') : null;
  const search = byId('studio-adr-search');
  const checkLabel = byId('studio-adr-only-archived') ? byId('studio-adr-only-archived').closest('label') : null;
  return {
    panel: rect(document.querySelector('.studio-board-workspace')),
    head: rect(document.querySelector('[data-testid="studio-topbar"]') || document.querySelector('.studio-topbar') || document.querySelector('header')),
    title: rect(titleEl),
    title_row: rect(titleEl ? titleEl.parentElement : null),
    toolbar_row: rect(search ? search.parentElement : null),
    search: rect(search),
    status_select: rect(byId('studio-adr-status-filter')),
    check_label: rect(checkLabel),
    check: rect(byId('studio-adr-only-archived')),
    new_btn: rect(byId('studio-adr-new')),
    index_box: rect(byId('studio-adr-index')),
    doc_btn_1: rect(document.querySelector('[data-testid="studio-adr-decision"][data-decision-id="decision-1"]')),
    reader_box: rect(byId('studio-adr-reader')),
    reader_chip: rect(byId('studio-adr-reader-code')),
    reader_status: rect(byId('studio-adr-reader-status')),
    markdown_btn: rect(byId('studio-adr-markdown')),
    edit_btn: rect(byId('studio-adr-edit')),
    substitute_btn: rect(byId('studio-adr-substitute')),
    reader_title: rect(byId('studio-adr-reader-title')),
    body_box: rect(byId('studio-adr-body')),
    relations_title: rect(byId('studio-adr-relations-title')),
    relation_1: rect(document.querySelector('[data-testid="studio-adr-relation-task"][data-task-id="HOD-101"]')),
    relation_2: rect(document.querySelector('[data-testid="studio-adr-relation-doc"]')),
  };
}
"""

PROTO_SUSTITUIR_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const panel = document.querySelector('#panel');
  const byText = (t) => panel ? Array.from(panel.querySelectorAll('button')).find(b => (b.textContent || '').includes(t)) || null : null;
  const stack = panel ? panel.querySelector('.stack') : null;
  const noteLabel = panel ? Array.from(panel.querySelectorAll('label')).find(l => (l.textContent || '').trim().startsWith('Motivo')) : null;
  const ws = document.querySelector('#workspace') || document.body;
  const main = document.querySelector('#mainContent') || ws;
  return {
    panel: rect(panel),
    head: rect(document.querySelector('#modalhead') || (panel ? panel.firstElementChild : null)),
    title: rect(document.querySelector('#modalTitle') || (panel ? panel.querySelector('h2') : null)),
    close_btn: rect(byText('Cerrar')),
    review_title: rect(stack ? stack.querySelector('b') : null),
    transition: rect(stack ? stack.querySelector('div') : null),
    candidate_select: rect(panel ? (document.querySelector('#dxNext') || panel.querySelector('select')) : null),
    no_candidate: rect(panel ? Array.from(panel.querySelectorAll('p')).find(e => (e.textContent || '').trim().startsWith('Antes debes aceptar')) || null : null),
    note_label: rect(noteLabel),
    note: rect(panel ? document.querySelector('#dxNote') : null),
    confirm_btn: rect(byText('Confirmar revisión')),
    page_title: rect(ws.querySelector('h1')),
    index_box: rect(main.querySelector('.dxIndex')),
    reader_box: rect(main.querySelector('.dxReader')),
  };
}
"""

CAND_SUSTITUIR_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const panel = byId('studio-adr-review-panel');
  const note = byId('studio-adr-review-note');
  const root = byId('studio-decisions');
  return {
    panel: rect(panel),
    head: rect(panel ? panel.firstElementChild : null),
    title: rect(panel ? panel.querySelector('h2') : null),
    close_btn: rect(byId('studio-adr-review-close')),
    review_title: rect(document.querySelector('.studio-adr-review-title')),
    transition: rect(byId('studio-adr-review-transition')),
    candidate_select: rect(byId('studio-adr-review-candidate')),
    no_candidate: rect(byId('studio-adr-review-no-candidate')),
    note_label: rect(note ? note.closest('label') : null),
    note: rect(note),
    confirm_btn: rect(byId('studio-adr-review-confirm')),
    page_title: rect(root ? root.querySelector('h1') : null),
    index_box: rect(byId('studio-adr-index')),
    reader_box: rect(byId('studio-adr-reader')),
  };
}
"""


def _proto_open_adr(page: Any) -> None:
    nav = page.locator("#rail button", has_text="Decisiones").first
    if not nav.is_visible():
        page.locator("#topbar button", has_text="Menú").first.click(timeout=10000)
        page.wait_for_timeout(500)
    nav.click(timeout=10000)
    page.wait_for_selector("#mainContent .dxIndex", timeout=10000)
    page.wait_for_timeout(800)


def _proto_open_sustituir(page: Any) -> None:
    _proto_open_adr(page)
    page.locator("#mainContent button", has_text="Sustituir por otra decisión").first.click(timeout=10000)
    page.wait_for_selector("#panel textarea", timeout=10000)
    page.wait_for_timeout(800)


def _reference_path(kit_root: Path, state: str, width: int) -> Path:
    if state == "sustituir":
        return kit_root / "referencia" / "estados" / f"sustituir-{width}.png"
    return kit_root / "referencia" / "pantallas" / f"adr-{width}.png"


def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
    """Render the kit prototype states locally: landmarks and raster check."""
    html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
    outdir = workdir / "proto-local"
    outdir.mkdir(parents=True, exist_ok=True)
    landmarks: dict[str, Any] = {}
    screenshots: dict[str, Path] = {}
    openers = {
        "adr": (_proto_open_adr, PROTO_ADR_LANDMARKS_JS),
        "sustituir": (_proto_open_sustituir, PROTO_SUSTITUIR_LANDMARKS_JS),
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
        cmp_result = region_compare326(reference, shot, box, state)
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
    if state == "sustituir":
        interactive = {"close_btn", "candidate_select", "note", "confirm_btn"}
    else:
        interactive = {"new_btn", "doc_btn_1", "markdown_btn", "edit_btn", "substitute_btn", "relation_1", "relation_2", "search", "status_select"}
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
    """Capture the six Visual.csv R9-14 cases (adr/sustituir x 3 sizes)."""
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
            page.goto(server.address + "/projects/hod/decisions")
            page.wait_for_selector('[data-testid="studio-adr-reader-title"]', timeout=30000)
            page.wait_for_function(
                "() => (document.querySelector('[data-testid=\"studio-adr-reader-title\"]')?.textContent || '').includes('Conservar Markdown')",
                timeout=30000,
            )
            page.wait_for_timeout(1000)
            if state == "sustituir":
                page.locator('[data-testid="studio-adr-substitute"]').click(timeout=10000)
                page.wait_for_selector('[data-testid="studio-adr-review-panel"]', timeout=10000)
                page.wait_for_selector('[data-testid="studio-adr-review-note"]', timeout=10000)
                page.wait_for_timeout(700)
            page.evaluate("document.fonts.ready")
            shot = outdir / f"{state}-{width}.png"
            page.screenshot(path=str(shot), animations="disabled")
            landmarks_js = CAND_SUSTITUIR_LANDMARKS_JS if state == "sustituir" else CAND_ADR_LANDMARKS_JS
            cand_landmarks = page.evaluate(landmarks_js)
            proto_landmarks = proto["landmarks"][f"{state}-{width}"]
            bands = bands_from_landmarks(state, proto_landmarks, height)
            reference = _reference_path(kit_root, state, width)
            box = region_box(state, width, height)
            pixels = region_compare326(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
            edge_keys = SUSTITUIR_EDGE_KEYS if state == "sustituir" else ADR_EDGE_KEYS
            edges = edge_compare326(proto_landmarks, cand_landmarks, width, edge_keys)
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


def _run_cli(binary: Path, cwd: Path, args: list[str]) -> tuple[int, str]:
	proc = subprocess.run(
		[str(binary), *args], cwd=str(cwd), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
		text=True, check=False, timeout=120,
	)
	return proc.returncode, (proc.stdout + proc.stderr)


def _seed_adr_body(binary: Path, master: Path, id_map: dict[str, Any]) -> dict[str, Any]:
    """Import the seed ADR body sections through admitted CLI operations.

    The shared builder creates the seed decision with ``decision create``
    plus a status edit but never imports the body sections from
    semilla.json (noted there as R9-14 scope), so the decision lands
    empty. The harness sets the three sections and the accepted status
    with ``decision edit`` on the master copy before the run copies are
    made (declared in ``seed.adr_body_adjustment``).
    """
    hod = id_map["projects"]["HOD"]
    dec_id = hod["decisions"]["4"]
    hod_dir = master / hod["dir"]
    code, out = _run_cli(binary, hod_dir, [
        "decision", "edit", dec_id, "--status", "accepted",
        "--context", 'Personas y agentes editan las mismas tareas.', "--decision", 'El navegador muestra proyecciones del repositorio. La autoridad de escritura permanece en Rust.',
        "--consequences", 'Cada operación contrasta la revisión antes de aplicar.',
    ])
    if code != 0:
        raise RuntimeError(f"decision body adjustment failed: {out.strip()[:300]}")
    view = _cli_decision_view(binary, hod_dir, dec_id)
    applied = {
        "project_prefix": "HOD",
        "seed_doc_id": 4,
        "decision_id": dec_id,
        "rc": code,
        "output_tail": out.strip()[-200:],
        "cli_status": _cli_field(view, "Status:"),
        "cli_sections_present": all(
            text in view for text in ('Personas y agentes editan las mismas tareas.', 'El navegador muestra proyecciones del repositorio. La autoridad de escritura permanece en Rust.', 'Cada operación contrasta la revisión antes de aplicar.')
        ),
    }
    if applied["cli_status"] != "accepted" or not applied["cli_sections_present"]:
        raise RuntimeError(f"decision body contrast failed: {applied}")
    return {
        "method": "decision edit <id> --status accepted --context/--decision/--consequences from semilla.json via CLI on the master seed",
        "applied": [applied],
    }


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


def _cli_decision_view(binary: Path, project_dir: Path, dec_id: str) -> str:
    proc = subprocess.run(
        [str(binary), "decision", "view", dec_id], cwd=str(project_dir),
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False, timeout=120,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"decision view {dec_id} failed rc={proc.returncode}: {(proc.stdout + proc.stderr)[:300]}")
    text = proc.stdout.decode("utf-8")
    return text[:-1] if text.endswith("\n") else text


def _cli_field(text: str, prefix: str) -> str | None:
    for line in text.splitlines():
        if line.startswith(prefix):
            return line[len(prefix):].strip()
    return None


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


def decisiones_dump(server: WsServer, binary: Path, master: Path, id_map: dict[str, Any]) -> dict[str, Any]:
    """Raw API + CLI dump of the seeded HOD decision state (pristine copy)."""
    hod = id_map["projects"]["HOD"]
    hod_dir = master / hod["dir"]
    dec1 = hod["decisions"]["4"]
    decisions_api = _api_json(server, "/projects/hod/api/decisions")
    full = _api_json(server, f"/projects/hod/api/decisions/{dec1}")
    tasks_api = _api_json(server, "/projects/hod/api/tasks")
    hod101 = next((task for task in tasks_api if task.get("id") == "HOD-101"), None)
    cli_view = _cli_decision_view(binary, hod_dir, dec1)
    return {
        "decisions": [
            {"id": d.get("id"), "title": d.get("title"), "status": d.get("status"), "supersededBy": d.get("supersededBy")}
            for d in decisions_api
        ],
        "seed_decision": {
            "id": full.get("id"), "title": full.get("title"), "status": full.get("status"),
            "supersededBy": full.get("supersededBy"), "resolutionReason": full.get("resolutionReason"),
            "context": full.get("context"), "decision": full.get("decision"),
            "consequences": full.get("consequences"),
        },
        "hod101": {
            "id": (hod101 or {}).get("id"),
            "documentation": (hod101 or {}).get("documentation"),
        } if hod101 else None,
        "cli_view_seed_decision": {
            "decision_id": dec1,
            "status": _cli_field(cli_view, "Status:"),
            "source_sha256": hashlib.sha256(cli_view.encode("utf-8")).hexdigest(),
            "excerpt": cli_view[:300],
        },
    }


TITLE_ACCEPT = "Decision R9-14 para aceptar"
TITLE_REJECT = "Decision R9-14 para rechazar"
TITLE_CANDIDATE = "Decision R9-14 sustituta"
NOTE_ACCEPT = "Aceptada en el recorrido R9-14."
NOTE_REJECT = "Rechazada en el recorrido R9-14."
NOTE_REOPEN = "Reabierta en el recorrido R9-14."
NOTE_SUBSTITUTE = "Sustituida por la decision candidata en R9-14."
NOTE_CHAIN = "La candidata queda sustituida por la aceptada en R9-14."
NOTE_CYCLE = "Cierre de ciclo R9-14 que no debe confirmarse."
TITLE_CONCURRENT = "Decision R9-14 concurrente"
NOTE_PANEL_CONCURRENT = "Motivo del panel que debe conservarse tras el 409."
NOTE_CONCURRENT_EDIT = "Edicion concurrente R9-14 fuera del panel."


def run_journeys(browser: Any, server: WsServer, binary: Path, workspace_copy: Path,
                 id_map: dict[str, Any]) -> dict[str, Any]:
    """Real R9-14 journeys over the decisions page and its review contract."""
    results: dict[str, Any] = {}
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    hod_dec1 = id_map["projects"]["HOD"]["decisions"]["4"]

    def cli_create_decision(title: str) -> str:
        code, out = _run_cli(binary, hod_dir, ["decision", "create", title])
        match = re.search(r"Created decision (\S+)", out)
        assert code == 0 and match, out[:300]
        return match.group(1)

    dec_accept = cli_create_decision(TITLE_ACCEPT)
    dec_reject = cli_create_decision(TITLE_REJECT)
    dec_candidate = cli_create_decision(TITLE_CANDIDATE)
    code_c, out_c = _run_cli(binary, hod_dir, ["decision", "edit", dec_candidate, "--status", "accepted"])
    assert code_c == 0, out_c[:300]
    titles = {
        hod_dec1: "Conservar Markdown como fuente de verdad",
        dec_accept: TITLE_ACCEPT,
        dec_reject: TITLE_REJECT,
        dec_candidate: TITLE_CANDIDATE,
    }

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
            if resp.request.method == "PUT" and "/api/decisions/" in resp.url:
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
                if page.locator('[data-testid="studio-adr-review-panel"]').count() > 0:
                    page.locator('[data-testid="studio-adr-review-close"]').click(timeout=3000)
                    page.wait_for_selector('[data-testid="studio-adr-review-panel"]', state="detached", timeout=3000)
                    page.wait_for_timeout(300)
            except Exception:
                pass
            try:
                if page.locator('[data-testid="studio-adr-editor"]').count() > 0:
                    page.locator('[data-testid="studio-adr-cancel"]').click(timeout=3000)
                    page.wait_for_selector('[data-testid="studio-adr-editor"]', state="detached", timeout=3000)
                    page.wait_for_timeout(300)
            except Exception:
                pass

    def wait_title(title: str) -> None:
        page.wait_for_function(
            "() => (document.querySelector('[data-testid=\"studio-adr-reader-title\"]')?.textContent || '').includes(" + json.dumps(title) + ")",
            timeout=30000,
        )
        page.wait_for_timeout(800)

    def goto_decision(dec_id: str) -> None:
        page.goto(server.address + f"/projects/hod/decisions/{dec_id}")
        page.wait_for_selector('[data-testid="studio-adr-reader-title"]', timeout=30000)
        wait_title(titles[dec_id])

    def status_text() -> str:
        return page.locator('[data-testid="studio-adr-reader-status"]').inner_text().strip()

    def focused_testid() -> str:
        return page.evaluate(
            "() => document.activeElement?.getAttribute('data-testid') || ''"
        )

    def api_decision(dec_id: str) -> dict[str, Any]:
        return _api_json(server, f"/projects/hod/api/decisions/{dec_id}")

    def cli_contrast(dec_id: str, expect_status: str, expect_reason: str | None = None,
                     expect_superseded_by: str | None = None) -> dict[str, Any]:
        view = _cli_decision_view(binary, hod_dir, dec_id)
        api = api_decision(dec_id)
        detail = {
            "decision_id": dec_id,
            "cli_status": _cli_field(view, "Status:"),
            "cli_reason": _cli_field(view, "Resolution reason:"),
            "cli_superseded_by": _cli_field(view, "Superseded by:"),
            "cli_chain": _cli_field(view, "Supersession chain:"),
            "api_status": api.get("status"),
            "api_superseded_by": api.get("supersededBy"),
            "api_reason": api.get("resolutionReason"),
        }
        assert detail["cli_status"] == expect_status, detail
        assert detail["api_status"] == expect_status, detail
        if expect_reason is not None:
            assert detail["cli_reason"] == expect_reason, detail
            assert detail["api_reason"] == expect_reason, detail
        if expect_superseded_by is not None:
            assert detail["cli_superseded_by"] == expect_superseded_by, detail
            assert detail["api_superseded_by"] == expect_superseded_by, detail
        return detail

    def confirm_review(note: str) -> None:
        page.locator('[data-testid="studio-adr-review-note"]').fill(note)
        put_responses.clear()
        page.locator('[data-testid="studio-adr-review-confirm"]').click(timeout=10000)

    def changed_decision_files(before: dict[str, str], after: dict[str, str]) -> list[str]:
        changed = _changed_keys(before, after)
        assert changed and all(k.startswith("project-hod/backlog/decisions/") for k in changed), changed
        return changed

    def journey_indice() -> dict[str, Any]:
        goto_decision(hod_dec1)
        count = page.locator('[data-testid="studio-adr-count"]').inner_text().strip()
        rows = [r.get_attribute("data-decision-id") for r in page.locator('[data-testid="studio-adr-decision"]').all()]
        chip = page.locator('[data-testid="studio-adr-reader-code"]').inner_text().strip()
        detail = {
            "count": count, "rows": rows, "chip": chip,
            "seed_status_text": status_text(),
            "relations_title": page.locator('[data-testid="studio-adr-relations-title"]').inner_text().strip(),
        }
        assert count == "4 decisiones", detail
        assert set(rows) == {hod_dec1, dec_accept, dec_reject, dec_candidate}, detail
        assert chip == "HOD-ADR-1", detail
        assert detail["seed_status_text"] == "Aceptada", detail
        assert detail["relations_title"] == "Relaciones · 1 (corpus visible)", detail
        page.locator(f'[data-testid="studio-adr-decision"][data-decision-id="{dec_candidate}"]').click(timeout=10000)
        wait_title(TITLE_CANDIDATE)
        assert status_text() == "Aceptada", status_text()
        page.locator(f'[data-testid="studio-adr-decision"][data-decision-id="{hod_dec1}"]').click(timeout=10000)
        wait_title(titles[hod_dec1])
        page.locator('[data-testid="studio-adr-search"]').fill("para aceptar")
        page.wait_for_timeout(600)
        search_rows = [r.get_attribute("data-decision-id") for r in page.locator('[data-testid="studio-adr-decision"]').all()]
        assert search_rows == [dec_accept], search_rows
        page.locator('[data-testid="studio-adr-search"]').fill("")
        page.wait_for_timeout(600)
        page.locator('[data-testid="studio-adr-status-filter"]').select_option(label="Propuesta")
        page.wait_for_timeout(600)
        filter_rows = {r.get_attribute("data-decision-id") for r in page.locator('[data-testid="studio-adr-decision"]').all()}
        assert filter_rows == {dec_accept, dec_reject}, filter_rows
        page.locator('[data-testid="studio-adr-status-filter"]').select_option(index=0)
        page.wait_for_timeout(600)
        restored = {r.get_attribute("data-decision-id") for r in page.locator('[data-testid="studio-adr-decision"]').all()}
        assert restored == {hod_dec1, dec_accept, dec_reject, dec_candidate}, restored
        detail.update({"search_rows": search_rows, "status_filter_rows": sorted(filter_rows), "filters_cleared_restore": True})
        return detail

    def journey_aceptar() -> dict[str, Any]:
        before = _tree_snapshot_workspace(workspace_copy)
        goto_decision(dec_accept)
        assert status_text() == "Propuesta", status_text()
        page.locator('[data-testid="studio-adr-accept"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', timeout=10000)
        transition = page.locator('[data-testid="studio-adr-review-transition"]').inner_text().strip()
        assert transition == "Propuesta → Aceptada", transition
        # Auto-focus asserted (HDB-326 correction): opening the panel
        # lands focus on the note, not on the opener button.
        focused_on_open = focused_testid()
        assert focused_on_open == "studio-adr-review-note", focused_on_open
        confirm_review(NOTE_ACCEPT)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', state="detached", timeout=15000)
        notice = page.locator('[data-testid="studio-adr-notice"]').inner_text().strip()
        assert "Aceptada" in notice, notice
        assert status_text() == "Aceptada", status_text()
        page.reload()
        page.wait_for_selector('[data-testid="studio-adr-reader-status"]', timeout=30000)
        wait_title(TITLE_ACCEPT)
        assert status_text() == "Aceptada", status_text()
        after = _tree_snapshot_workspace(workspace_copy)
        changed = changed_decision_files(before, after)
        detail = cli_contrast(dec_accept, "accepted", NOTE_ACCEPT)
        detail.update({
            "transition": transition, "notice": notice, "put_responses": list(put_responses),
            "changed_keys": changed, "reader_status_after_reload": status_text(),
            "focused_on_open": focused_on_open,
        })
        assert any(pr["status"] == 200 for pr in put_responses), detail
        assert len(changed) == 1 and dec_accept in changed[0], detail
        return detail

    def journey_rechazar() -> dict[str, Any]:
        before = _tree_snapshot_workspace(workspace_copy)
        goto_decision(dec_reject)
        assert status_text() == "Propuesta", status_text()
        page.locator('[data-testid="studio-adr-reject"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', timeout=10000)
        transition = page.locator('[data-testid="studio-adr-review-transition"]').inner_text().strip()
        assert transition == "Propuesta → Rechazada", transition
        confirm_review(NOTE_REJECT)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', state="detached", timeout=15000)
        page.wait_for_selector('[data-testid="studio-adr-notice"]', timeout=15000)
        assert status_text() == "Rechazada", status_text()
        page.reload()
        page.wait_for_selector('[data-testid="studio-adr-reader-status"]', timeout=30000)
        wait_title(TITLE_REJECT)
        assert status_text() == "Rechazada", status_text()
        after = _tree_snapshot_workspace(workspace_copy)
        changed = changed_decision_files(before, after)
        detail = cli_contrast(dec_reject, "rejected", NOTE_REJECT)
        detail.update({
            "transition": transition, "put_responses": list(put_responses),
            "changed_keys": changed, "reader_status_after_reload": status_text(),
        })
        assert any(pr["status"] == 200 for pr in put_responses), detail
        assert len(changed) == 1 and dec_reject in changed[0], detail
        return detail

    def journey_reabrir() -> dict[str, Any]:
        before = _tree_snapshot_workspace(workspace_copy)
        goto_decision(dec_reject)
        assert status_text() == "Rechazada", status_text()
        page.locator('[data-testid="studio-adr-reopen"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', timeout=10000)
        transition = page.locator('[data-testid="studio-adr-review-transition"]').inner_text().strip()
        assert transition == "Rechazada → Propuesta", transition
        confirm_review(NOTE_REOPEN)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', state="detached", timeout=15000)
        page.wait_for_selector('[data-testid="studio-adr-notice"]', timeout=15000)
        assert status_text() == "Propuesta", status_text()
        after = _tree_snapshot_workspace(workspace_copy)
        changed = changed_decision_files(before, after)
        detail = cli_contrast(dec_reject, "proposed", NOTE_REOPEN, expect_superseded_by=None)
        detail.update({"transition": transition, "changed_keys": changed})
        assert detail["api_superseded_by"] in (None, ""), detail
        assert len(changed) == 1 and dec_reject in changed[0], detail
        return detail

    def journey_sustituir() -> dict[str, Any]:
        before = _tree_snapshot_workspace(workspace_copy)
        goto_decision(hod_dec1)
        assert status_text() == "Aceptada", status_text()
        page.locator('[data-testid="studio-adr-substitute"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', timeout=10000)
        transition = page.locator('[data-testid="studio-adr-review-transition"]').inner_text().strip()
        assert transition == "Aceptada → Sustituida", transition
        options = [
            opt.get_attribute("value")
            for opt in page.locator('[data-testid="studio-adr-review-candidate"] option').all()
        ]
        assert dec_candidate in options and dec_accept in options and hod_dec1 not in options, options
        page.locator('[data-testid="studio-adr-review-candidate"]').select_option(value=dec_candidate)
        confirm_review(NOTE_SUBSTITUTE)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', state="detached", timeout=15000)
        notice = page.locator('[data-testid="studio-adr-notice"]').inner_text().strip()
        assert "Sustituida" in notice, notice
        assert status_text() == "Sustituida", status_text()
        fwd = page.locator(f'[data-testid="studio-adr-relation-decision"][data-decision-id="{dec_candidate}"][data-relation="superseded-by"]')
        assert fwd.count() == 1 and "Sustituida por" in fwd.inner_text(), fwd.count()
        fwd_text = fwd.inner_text().strip()
        fwd.click(timeout=10000)
        wait_title(TITLE_CANDIDATE)
        back = page.locator(f'[data-testid="studio-adr-relation-decision"][data-decision-id="{hod_dec1}"][data-relation="supersedes"]')
        assert back.count() == 1 and "Sustituye a" in back.inner_text(), back.count()
        back_text = back.inner_text().strip()
        page.reload()
        page.wait_for_selector('[data-testid="studio-adr-reader-title"]', timeout=30000)
        wait_title(TITLE_CANDIDATE)
        assert page.locator(f'[data-testid="studio-adr-relation-decision"][data-decision-id="{hod_dec1}"][data-relation="supersedes"]').count() == 1
        after = _tree_snapshot_workspace(workspace_copy)
        changed = changed_decision_files(before, after)
        detail = cli_contrast(hod_dec1, "superseded", NOTE_SUBSTITUTE, expect_superseded_by=dec_candidate)
        cand_view = _cli_decision_view(binary, hod_dir, dec_candidate)
        detail.update({
            "transition": transition, "candidate_options": options,
            "forward_row_text": fwd_text, "backward_row_text": back_text,
            "candidate_cli_has_no_superseded_by_line": _cli_field(cand_view, "Superseded by:") is None,
            "put_responses": list(put_responses), "changed_keys": changed,
        })
        assert detail["candidate_cli_has_no_superseded_by_line"], detail
        assert len(changed) == 1 and hod_dec1 in changed[0], detail
        return detail

    def journey_ciclo() -> dict[str, Any]:
        # Close the chain forward first: candidate superseded by the accepted one.
        goto_decision(dec_candidate)
        assert status_text() == "Aceptada", status_text()
        page.locator('[data-testid="studio-adr-substitute"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', timeout=10000)
        page.locator('[data-testid="studio-adr-review-candidate"]').select_option(value=dec_accept)
        confirm_review(NOTE_CHAIN)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', state="detached", timeout=15000)
        page.wait_for_selector('[data-testid="studio-adr-notice"]', timeout=15000)
        assert status_text() == "Sustituida", status_text()
        chain_detail = cli_contrast(dec_candidate, "superseded", NOTE_CHAIN, expect_superseded_by=dec_accept)
        # Now try to close the cycle: accepted -> superseded by the seed decision.
        before = _tree_snapshot_workspace(workspace_copy)
        goto_decision(dec_accept)
        assert status_text() == "Aceptada", status_text()
        page.locator('[data-testid="studio-adr-substitute"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', timeout=10000)
        page.locator('[data-testid="studio-adr-review-candidate"]').select_option(value=hod_dec1)
        page.locator('[data-testid="studio-adr-review-note"]').fill(NOTE_CYCLE)
        put_responses.clear()
        page.locator('[data-testid="studio-adr-review-confirm"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-error"]', timeout=15000)
        page.wait_for_timeout(700)
        error_text = page.locator('[data-testid="studio-adr-review-error"]').inner_text().strip()
        panel_open = page.locator('[data-testid="studio-adr-review-panel"]').count() == 1
        notice_visible = page.locator('[data-testid="studio-adr-notice"]').count() > 0
        after = _tree_snapshot_workspace(workspace_copy)
        changed = _changed_keys(before, after)
        detail = cli_contrast(dec_accept, "accepted")
        detail.update({
            "chain_step": chain_detail,
            "cycle_error_text": error_text,
            "panel_stays_open": panel_open,
            "false_success_notice_visible": notice_visible,
            "put_responses": list(put_responses),
            "tree_identical_after_cycle": changed == [],
            "changed_keys": changed,
        })
        assert "cycle" in error_text.lower(), detail
        assert panel_open and not notice_visible, detail
        assert any(pr["status"] == 400 for pr in put_responses), detail
        assert changed == [], detail
        page.locator('[data-testid="studio-adr-review-close"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', state="detached", timeout=10000)
        page.reload()
        page.wait_for_selector('[data-testid="studio-adr-reader-status"]', timeout=30000)
        wait_title(TITLE_ACCEPT)
        assert status_text() == "Aceptada", status_text()
        detail["reader_status_after_reload"] = status_text()
        return detail

    def journey_cancelar() -> dict[str, Any]:
        goto_decision(hod_dec1)
        assert status_text() == "Sustituida", status_text()
        before = _tree_snapshot_workspace(workspace_copy)
        page.locator('[data-testid="studio-adr-reopen"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', timeout=10000)
        page.locator('[data-testid="studio-adr-review-note"]').fill("Revision cancelada en R9-14.")
        page.locator('[data-testid="studio-adr-review-close"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', state="detached", timeout=10000)
        page.wait_for_timeout(500)
        after = _tree_snapshot_workspace(workspace_copy)
        changed = _changed_keys(before, after)
        assert changed == [], changed
        assert status_text() == "Sustituida", status_text()
        return {"tree_identical_after_cancel": True, "changed_keys": changed, "status_kept": status_text()}

    def journey_concurrente() -> dict[str, Any]:
        # HDB-326 correction negative: open the review panel (the
        # fence captures the served revision at open), edit the same
        # decision concurrently through a legacy direct-API PUT,
        # then confirm in the panel. The panel PUT must answer 409
        # visibly, write nothing, keep the concurrent text on disk
        # (CLI/API contrast) and keep the panel draft in the note.
        dec_id = cli_create_decision(TITLE_CONCURRENT)
        titles[dec_id] = TITLE_CONCURRENT
        goto_decision(dec_id)
        assert status_text() == "Propuesta", status_text()
        page.locator('[data-testid="studio-adr-accept"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', timeout=10000)
        focused_on_open = focused_testid()
        assert focused_on_open == "studio-adr-review-note", focused_on_open
        page.locator('[data-testid="studio-adr-review-note"]').fill(NOTE_PANEL_CONCURRENT)
        concurrent_req = urllib.request.Request(
            server.address + f"/projects/hod/api/decisions/{dec_id}",
            data=json.dumps({
                "status": "rejected",
                "resolutionReason": NOTE_CONCURRENT_EDIT,
            }).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="PUT",
        )
        try:
            with urllib.request.urlopen(concurrent_req, timeout=20) as resp:
                concurrent_status = resp.status
                resp.read()
        except urllib.error.HTTPError as exc:
            concurrent_status = exc.code
            exc.read()
        assert concurrent_status == 200, concurrent_status
        after_concurrent = _tree_snapshot_workspace(workspace_copy)
        put_responses.clear()
        page.locator('[data-testid="studio-adr-review-confirm"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-error"]', timeout=15000)
        page.wait_for_timeout(700)
        error_text = page.locator('[data-testid="studio-adr-review-error"]').inner_text().strip()
        panel_open = page.locator('[data-testid="studio-adr-review-panel"]').count() == 1
        note_kept = page.locator('[data-testid="studio-adr-review-note"]').input_value()
        notice_visible = page.locator('[data-testid="studio-adr-notice"]').count() > 0
        after_confirm = _tree_snapshot_workspace(workspace_copy)
        changed_after_409 = _changed_keys(after_concurrent, after_confirm)
        detail = cli_contrast(dec_id, "rejected", NOTE_CONCURRENT_EDIT)
        detail.update({
            "focused_on_open": focused_on_open,
            "concurrent_put_status": concurrent_status,
            "conflict_error_text": error_text,
            "panel_stays_open": panel_open,
            "panel_note_preserved": note_kept == NOTE_PANEL_CONCURRENT,
            "panel_note_value": note_kept,
            "false_success_notice_visible": notice_visible,
            "put_responses": list(put_responses),
            "changed_keys_after_409": changed_after_409,
        })
        assert "concurrently" in error_text.lower(), detail
        assert panel_open and note_kept == NOTE_PANEL_CONCURRENT, detail
        assert not notice_visible, detail
        assert any(pr["status"] == 409 for pr in put_responses), detail
        assert changed_after_409 == [], detail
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
            mpage.goto(server.address + f"/projects/hod/decisions/{hod_dec1}")
            mpage.wait_for_selector('[data-testid="studio-adr-reader-title"]', timeout=30000)
            mpage.wait_for_timeout(1000)
            search_box = mpage.locator('[data-testid="studio-adr-search"]').bounding_box()
            scroll_w = mpage.evaluate("() => document.documentElement.scrollWidth")
            inner_w = mpage.evaluate("() => window.innerWidth")
            detail = {
                "search_box": search_box,
                "scroll_width": scroll_w, "inner_width": inner_w,
                "no_horizontal_overflow": scroll_w <= inner_w + 1,
                "reader_title": mpage.locator('[data-testid="studio-adr-reader-title"]').inner_text().strip(),
            }
            assert detail["no_horizontal_overflow"], detail
            assert search_box and search_box["x"] >= 0 and search_box["x"] + search_box["width"] <= 390, detail
            return detail
        finally:
            mctx.close()

    def journey_clasico() -> dict[str, Any]:
        # Own context without the init script: that script re-seeds
        # the frame preference on every navigation, so the classic
        # control must toggle after load and reload in a clean context.
        cctx = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
                                   timezone_id="Europe/Madrid", color_scheme="light")
        cpage = cctx.new_page()
        try:
            cpage.goto(server.address + "/projects/hod/decisions")
            cpage.wait_for_selector('[data-testid="studio-decisions"]', timeout=30000)
            cpage.evaluate("localStorage.setItem('hodei.studioNavigation', 'false')")
            cpage.reload()
            cpage.wait_for_selector('section[aria-label="Decision log"]', timeout=30000)
            cpage.wait_for_timeout(900)
            studio_present = cpage.locator('[data-testid="studio-decisions"]').count() > 0
            classic_text = cpage.locator('section[aria-label="Decision log"]').inner_text()
            assert not studio_present, "studio root must not render with the frame off"
            assert "Conservar Markdown" in classic_text, classic_text[:200]
            return {
                "studio_root_absent_with_frame_off": studio_present is False,
                "classic_log_shows_seed_decision": "Conservar Markdown" in classic_text,
            }
        finally:
            cctx.close()

    goto_decision(hod_dec1)
    record("indice_y_lectura", journey_indice)
    record("aceptar_con_motivo", journey_aceptar)
    record("rechazar_con_motivo", journey_rechazar)
    record("reabrir_tras_rechazo", journey_reabrir)
    record("sustituir_y_procedencia", journey_sustituir)
    record("ciclo_no_confirmado", journey_ciclo)
    record("cancelar_sin_escritura", journey_cancelar)
    record("concurrente_409", journey_concurrente)
    record("movil_lectura", journey_movil)
    record("clasico_renderiza", journey_clasico)
    results["_extra_decisions"] = {
        "accepted_via_ui": dec_accept, "rejected_via_ui": dec_reject, "candidate": dec_candidate,
    }
    results["_page_errors"] = page_errors
    results["_put_responses"] = put_responses
    context.close()
    return results


def api_negatives(server: WsServer, binary: Path, workspace_copy: Path,
                  id_map: dict[str, Any]) -> dict[str, Any]:
    """Direct decision-review contract checks on scratch records (after journeys).

    - POST creates scratch decisions; PUT accepts two of them.
    - PUT substitutes A by B and B by C (forward chain over the API).
    - PUT closing the cycle (C superseded by A) answers 400 naming the
      cycle and writes nothing (decisions directory byte-identical).
    - PUT self-supersession and PUT with an unknown replacement also
      answer 400 without writing.
    - Revision fence (HDB-326 correction): a stale expectedRevision
      answers 409 writing nothing; the served revision writes 200,
      serves the new revision and contrasts by CLI decision view;
      a legacy PUT without revision still writes (declared compat).
    """
    out: dict[str, Any] = {}
    checks: dict[str, bool] = {}
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    decisions_dir = hod_dir / "backlog" / "decisions"
    base = server.address + "/projects/hod/api/decisions"

    def call(method: str, suffix: str, body: dict[str, Any] | None) -> dict[str, Any]:
        data = json.dumps(body).encode("utf-8") if body is not None else None
        req = urllib.request.Request(
            base + suffix, data=data,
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

    def dir_bytes() -> dict[str, str]:
        snapshot: dict[str, str] = {}
        if decisions_dir.is_dir():
            for path in sorted(decisions_dir.rglob("*")):
                if path.is_file():
                    snapshot[path.relative_to(decisions_dir).as_posix()] = hashlib.sha256(path.read_bytes()).hexdigest()
        return snapshot

    created: dict[str, str] = {}
    create_results: dict[str, Any] = {}
    for key, title in (("a", "Negativo R9-14 A"), ("b", "Negativo R9-14 B"), ("c", "Negativo R9-14 C")):
        res = call("POST", "", {"title": title})
        create_results[key] = res
        checks[f"create_{key}"] = res["http_status"] in (200, 201) and bool((res.get("json") or {}).get("id"))
        created[key] = str((res.get("json") or {}).get("id") or "")
    out["create"] = create_results
    out["ids"] = created
    assert all(created.values()), created

    for key in ("b", "c"):
        res = call("PUT", f"/{created[key]}", {"status": "accepted", "resolutionReason": "Aceptada en el negativo R9-14."})
        out[f"accept_{key}"] = res
        checks[f"accept_{key}_200"] = res["http_status"] == 200

    res_ab = call("PUT", f"/{created['a']}", {
        "status": "superseded", "supersededBy": created["b"],
        "resolutionReason": "Sustituida por B en el negativo R9-14.",
    })
    out["substitute_a_by_b"] = res_ab
    checks["substitute_a_by_b_200"] = res_ab["http_status"] == 200
    get_a = call("GET", f"/{created['a']}", None)
    checks["get_a_superseded_by_b"] = (get_a.get("json") or {}).get("supersededBy") == created["b"]

    res_bc = call("PUT", f"/{created['b']}", {
        "status": "superseded", "supersededBy": created["c"],
        "resolutionReason": "Sustituida por C en el negativo R9-14.",
    })
    out["substitute_b_by_c"] = res_bc
    checks["substitute_b_by_c_200"] = res_bc["http_status"] == 200

    before_cycle = dir_bytes()
    res_cycle = call("PUT", f"/{created['c']}", {
        "status": "superseded", "supersededBy": created["a"],
        "resolutionReason": "Ciclo R9-14 que no debe confirmarse.",
    })
    out["cycle_put"] = res_cycle
    checks["cycle_400"] = res_cycle["http_status"] == 400
    checks["cycle_message_names_cycle"] = "cycle" in res_cycle["body"].lower()
    checks["cycle_writes_nothing"] = dir_bytes() == before_cycle
    get_c = call("GET", f"/{created['c']}", None)
    out["get_c_after_cycle"] = get_c
    checks["cycle_state_kept"] = (
        (get_c.get("json") or {}).get("status") == "accepted"
        and not (get_c.get("json") or {}).get("supersededBy")
    )

    before_self = dir_bytes()
    res_self = call("PUT", f"/{created['a']}", {"supersededBy": created["a"]})
    out["self_put"] = res_self
    checks["self_400"] = res_self["http_status"] == 400
    checks["self_writes_nothing"] = dir_bytes() == before_self

    before_unknown = dir_bytes()
    res_unknown = call("PUT", f"/{created['c']}", {
        "status": "superseded", "supersededBy": "decision-9999",
        "resolutionReason": "Sustituta inexistente en R9-14.",
    })
    out["unknown_put"] = res_unknown
    checks["unknown_replacement_400"] = res_unknown["http_status"] == 400
    checks["unknown_writes_nothing"] = dir_bytes() == before_unknown

    # Revision fence (HDB-326 correction): reads serve `revision`;
    # a stale PUT answers 409 writing nothing; the served fence
    # writes 200 and serves the new revision (contrasted by CLI
    # `decision view`); the legacy unfenced PUT still writes.
    get_c_fence = call("GET", f"/{created['c']}", None)
    served_revision = str((get_c_fence.get("json") or {}).get("revision") or "")
    out["fence_get_c"] = get_c_fence
    checks["fence_revision_served"] = len(served_revision) == 64

    before_stale = dir_bytes()
    res_stale = call("PUT", f"/{created['c']}", {
        "resolutionReason": "Razon con cerca obsoleta R9-14.",
        "expectedRevision": "0" * 64,
    })
    out["fence_stale_put"] = res_stale
    checks["fence_stale_409"] = res_stale["http_status"] == 409
    checks["fence_stale_writes_nothing"] = dir_bytes() == before_stale

    res_fenced = call("PUT", f"/{created['c']}", {
        "resolutionReason": "Razon cercada R9-14.",
        "expectedRevision": served_revision,
    })
    out["fence_correct_put"] = res_fenced
    checks["fence_correct_200"] = res_fenced["http_status"] == 200
    new_revision = str((res_fenced.get("json") or {}).get("revision") or "")
    checks["fence_serves_new_revision"] = len(new_revision) == 64 and new_revision != served_revision
    get_c_fenced = call("GET", f"/{created['c']}", None)
    checks["fence_get_revision_matches"] = (get_c_fenced.get("json") or {}).get("revision") == new_revision
    cli_c_view = _cli_decision_view(binary, hod_dir, created["c"])
    checks["fence_cli_contrast"] = _cli_field(cli_c_view, "Resolution reason:") == "Razon cercada R9-14."

    res_legacy = call("PUT", f"/{created['c']}", {
        "resolutionReason": "Razon legacy sin cerca R9-14.",
    })
    out["fence_legacy_put"] = res_legacy
    checks["fence_legacy_without_revision_200"] = res_legacy["http_status"] == 200

    out["checks"] = checks
    return out


EXCEPTIONS = [
    "Regiones entregadas (AC5): recorte de contenido x=[234,W) escritorio / x=[0,W) movil, y=[0,H) en las seis filas R9-14 (adr y sustituir en Visual.csv y Recorridos.csv). El rail (R9-02) queda fuera; el topbar compartido (R9-03) entra en el recorte y su residuo vive en el resto medido.",
    "Relacion con HOD-DOC-1 (dato del modelo, no presentacion): el prototipo lista la fila del documento DOC-1 porque su semilla embebida declara related:[1] sobre ADR-4; el modelo Rust de decisiones no tiene campo de relacion con documentos (solo tareas enlazadas por documentation, cadena supersededBy y origen registrado), asi que el candidato pinta Relaciones · 1 (corpus visible) (HOD-101) frente a las 2 del prototipo. El coste vive en los slices relacion_2/relaciones_titulo y en el inventario de controles (relation_2 ausente declarado aqui).",
    "Fecha del lector (dato, no presentacion): el prototipo pinta «v1» (contador de revisiones de su base embebida); el contrato Rust de decisiones no almacena contador de revisiones (la revision SHA del fichero si se sirve desde la correccion HDB-326 como cerca de escritura, pero el lector no la pinta en su lugar), asi que el candidato muestra la fecha servida (updatedDate o date) en su lugar. Los bordes de markdown_btn/edit_btn quedan fuera del alcance de ADR_EDGE_KEYS por ese desplazamiento (medidos en slices), como en HDB-322.",
    "Etiquetas de estado (presentacion): el candidato pinta las etiquetas en español (Propuesta/Aceptada/Rechazada/Sustituida) para los cuatro estados estandar y el valor configurado servido en cualquier otro caso; los valores que viajan por API/CLI son los configurados servidos por Rust (proposed/accepted/rejected/superseded o los del proyecto).",
    "Cuerpo por secciones (dato del modelo): el lector pinta las secciones servidas (Contexto, Decisión, Consecuencias y Alternativas si existe) con los mismos textos de la semilla del prototipo; el prototipo pinta su markdown libre con esos mismos encabezados. Sin seccion Alternativas en la semilla, esa fila no aparece en ninguna de las dos superficies.",
    "Residuo numerico sobre el 1 % (medido por slices; bordes y planos cumplen en las seis filas: edge_max <=4 px escritorio / <=3 px movil, flat_max=0; el suelo del rasterizador del kit es 0 px en las seis filas, medido sin candidato en visual.same_rasterizer_kit_vs_local). El FAIL se mantiene en las seis filas: ninguna excepcion convierte un DIFERENCIA en PASS, y aun restando todo el dato declarado, adr-1280 y adr-390 siguen sobre el 1 %. adr-1280x720 (1,504 %; 11330 px, exceso +3.798,8 px sobre 7531,2 px): decision_1 (2967 px) es sobre todo el titulo identico desplazado -3,03 px (linea de codigo 792 + titulo 2175; deriva de layout), relacion_1 (1954 px) y cuerpo (1579 px) son glifos identicos con distinto raster por origen fraccional (AA), y solo la fila DOC ausente (relacion_2, 1333 px) es dato del modelo. adr-390x844 (3,22 %; 10599 px, exceso +7.307,4 px sobre 3291,6 px): relation_2 aporta 0 px (fuera del viewport) y la fecha 0 (oculta en movil); los 10599 px son cuerpo (3741 px) + decision_1 (2265 px) + toolbar (1893 px: buscador 737 + estado_select 244 + nuevo 912) con deriva sistematica de +2,0 px. La correccion web 0127, re-medida, degrada ademas las filas que antes cumplian el 1 %, por los textos honestos que manda el dictamen: el aviso sin candidatas ya no coincide con el del prototipo (aviso_sin_candidata 1578 px en las tres sustituir, mas el interior del panel atribuido en el grupo panel: 3674 px a 1440/1280 y 2846 px a 390, anillo del auto-foco incluido), el sufijo «(corpus visible)» del titulo de relaciones (relaciones_titulo de 45 a 630 px en adr-1440 y adr-1280, y su reflejo en el fondo de sustituir) y ese mismo titulo tras el panel; resultado: adr-1440 1,024 % (exceso +259 px), sustituir-1440 1,331 % (+3.595 px), sustituir-1280 1,679 % (+5.110,8 px) y sustituir-390 1,942 % (+3.099,4 px), todas DIFERENCIA con bordes y planos dentro de tolerancia. El exceso queda descompuesto por elemento en element_slices (grupos + resto reconciliado); la revision independiente debe aceptar o rechazar esta acotacion.",
    "Editor de decisiones (superficie de recorrido, fuera de las regiones visuales entregadas): el panel edita titulo y las cuatro secciones del modelo Rust; el prototipo edita markdown libre con split y enlazado de tareas/documentos. Se conserva la nota del prototipo (un cambio de contenido reabre propuesta, ahora por el motor Rust) y el contraste por relectura antes de dar por guardado. Desde la correccion HDB-326 el editor tambien va cercado: envia siempre la revision servida capturada al abrir y se niega fail-closed si falta (un 409 conserva los campos escritos).",
    "Titulo del panel de revision (dato de la semilla, fuera de SUSTITUIR_EDGE_KEYS): el codigo servido es HOD-ADR-1 frente al HOD-ADR-4 embebido del prototipo; el glifo 1 es mas estrecho que el 4 y el ancho del titulo difiere en 5 px medidos (dw=5, resto de bordes 0). Se mide en el slice titulo_panel; no es un defecto de presentacion.",
    "Procedencia sin historial (dato del modelo): el prototipo guarda review[] con actor y nota por revision; Rust persiste solo resolutionReason (ultimo) y la cadena supersededBy. La pagina recorre origen registrado, sustituciones directas en ambos sentidos (el inverso se deriva del corpus visible) y muestra la razon vigente; no hay diario por actor que pintar. El conteo declara su alcance («Relaciones · N (corpus visible)») y, si el puntero `supersededBy` servido nombra una sucesora fuera del corpus visible, su fila lo dice («fuera del corpus visible») en vez de fingir totalidad.",
    "Perfil hosted sin permiso (alcance exacto): el arnes de navegador es local; la negativa gated se ejerce en el router real por el focal Rust escapes::ac2_readonly_decision_review_denied_hosted_hdb326 (salida persistida en compat/evidence/hdb-326/decisions-hosted.txt): un principal con lectura y sin WriteDecision conserva el GET 200 y cada PUT de revision (aceptar, rechazar, sustituir) responde la denegacion real 403 Forbidden de la puerta de ruta WriteDecision sin tocar el store (bytes del fichero identicos antes/despues); un principal sin acceso a la decision recibe el mismo 403, y un PUT sobre la inexistente decision-9999 recibe el mismo 403 y el mismo cuerpo que sobre una existente sin permiso (sin oraculo de existencia, sin crear fichero). La rama 404 del handler put_decision (denegacion por registro tras pasar la puerta de ruta) queda declarada y no ejercitada por este focal. Los negativos de API locales de este recibo cubren ciclo, auto-sustitucion y sustituta desconocida. No se afirma recorrido de navegador hosted.",
]

NOT_RUN = [
    "Lector de pantalla real sobre la superficie: no ejecutado (sin lector en el arnes); landmarks, aria-labels (Estado de decisión, Motivo, Decisión que la sustituye), roles de dialogo y navegacion por teclado basica se ejercitan por DOM en los recorridos.",
    "Foco asertado en el arnes: al abrir el panel de revision el foco cae en la nota (activeElement verificado por DOM en los recorridos aceptar y concurrente). La pintura del anillo de foco no se aserta en pixeles.",
    "Perfil hosted gated en navegador: sin servidor gated en este arnes (ver excepciones); el sin-permiso se cubre en la puerta del contrato por focales Rust y codigo, no por recorrido de navegador.",
    "Modo de un solo proyecto sin workspace: la pagina lee el proyecto servido y aplica la misma maqueta; la evidencia visual y de recorridos es sobre la copia workspace de laboratorio.",
    "Correccion independiente del cotejo numerico: pendiente (esta corrida es la primera evidencia de R9-14); cada afirmacion de cotejo corresponde a lo asertado por el comparador del arnes.",
]

RISKS = [
    "La pagina Studio cerca siempre sus PUT de decisiones: envia la revision servida capturada al abrir el panel o el editor y se niega fail-closed si falta; un cambio concurrente entre abrir y confirmar responde 409 visible sin escribir, con el texto concurrente intacto y el borrador del panel conservado (recorrido concurrente_409 y focal decision_revision). El PUT legacy sin expectedRevision sigue escribiendo por API directa, como en documentos (compatibilidad declarada): la CLI, el MCP y las paginas clasicas de decisiones no lo cercan, fuera del alcance del panel R9-14, y dos escrituras legacy concurrentes se aplican en orden sin 409.",
    "Aceptar/rechazar/sustituir/reabrir no exigen un valor de estado concreto mas alla del vocabulario configurado del proyecto: con estados personalizados que no incluyan los estandar, la pagina resuelve el valor configurado equivalente si existe y en su defecto envia la clave estandar (el servidor la rechaza si no esta configurada y el panel muestra el error real).",
    "El enlace inverso (Sustituye a) se deriva escaneando el corpus visible y el archivo, y el titulo de relaciones declara ese alcance («corpus visible»): si la sucesora nombrada por el puntero servido queda fuera del alcance autorizado del principal, su fila lo dice («fuera del corpus visible») en vez de omitirla en silencio, sin afirmar que no exista.",
    "Archivar la sustituta despues de enlazar conserva el puntero (el motor lo admite al archivar) y la fila se pinta desde la lista de archivo con marca (archivo); restaurar la deja operativa sin tocar el enlace.",
    "El veredicto numerico se lee junto a element_slices: cualquier exceso sobre el 1% queda descompuesto por elemento (grupos + resto reconciliado) y las excepciones acotan su causa medida. La revision independiente debe aceptar o rechazar cada excepcion.",
]


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-326" not in line]
	return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB326 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB326 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB326 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb326-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-326",
		"alcance": "R9-14 decisiones, origen y sustitucion (pagina Decisiones Studio: indice con estado destacado, cuerpo por secciones, tareas vinculadas, revision aceptar/rechazar/reabrir/sustituir sobre PUT /api/decisions/{id} y recorrido de procedencia) sobre el DecisionStore y los contratos Rust existentes",
		"metodo": {
			"regions": "adr/sustituir crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded)",
			"bands": "adr: cabecera/barra/indice_y_lector/relaciones; sustituir: cabecera/panel/formulario/confirmar, cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is ADR_EDGE_KEYS / SUSTITUIR_EDGE_KEYS only",
			"flats": "median RGB patches within +/-5 per channel at landmark-derived points",
			"journeys": "real mouse travel in Playwright over the workspace lab copy: open the seeded ADR (highlighted status, sectioned body, HOD-101 relation), search and status-filter the index; accept a proposed decision and reject another with a recorded reason (each contrasted by CLI decision view, by API re-read and by page reload, with the disk diff confined to the decided file); reopen the rejected one; substitute the seeded accepted decision by an accepted candidate and walk provenance both ways (forward row Sustituida por, reverse row Sustituye a, CLI Superseded by/chain lines, reload persistence); close the chain and attempt the cycle back to the seed decision (panel shows the real 400 cycle refusal, no success notice, tree byte-identical); cancel a review without writing; open a review panel (focus asserted on the note), edit the same decision concurrently through a legacy direct-API PUT and confirm in the panel (real 409 shown, concurrent text intact by CLI/API contrast, panel draft preserved, nothing written by the confirm); mobile overflow check; classic-frame control renders the classic Decision log",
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
	adr_adj: dict[str, Any] = {}
	dec_dump: dict[str, Any] = {}
	try:
		visual_rows, manifest = load_visual(kit_root)
		kit_check = verify_references(kit_root, manifest)
		manifest_doc = {
			"visual_rows": len(visual_rows),
			"unique_references": len(manifest),
			"r9_14_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-14"),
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
		adr_adj = _seed_adr_body(Path(binary), master, id_map)
		receipt["seed"] = {
			"projects": id_map["projects"],
			"board_counts_hod": id_map["board_counts_hod"],
			"board_counts_ok": counts_ok,
			"adr_body_adjustment": adr_adj,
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
				dec_dump = decisiones_dump(server1, Path(binary), master, id_map)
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
		receipt["decisiones_dump"] = dec_dump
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
			"adr/sustituir regions within R9-14 tolerances and journeys pass"
			if product_pass else
			"adr/sustituir region diverges from Studio or a journey failed; see visual cases, journeys and exceptions (excess decomposed in element_slices)"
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
		print(f"HDB326 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB326 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB326 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB326 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB326-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-326", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb326-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/adr-1440.png"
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

		with tempfile.TemporaryDirectory(prefix="hdb326-region-") as tmp:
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
			ok_same = region_compare326(ref_p, same_p, (0, 0, 400, 200), "adr")
			ok_shift = region_compare326(ref_p, shifted_p, (0, 0, 400, 200), "adr")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			empty_land = {"title": {"x": 20, "y": 20, "w": 40, "h": 20}}
			proto_land = dict(empty_land)
			cand_land = dict(empty_land)
			ok_sliced = region_compare326(ref_p, sliced_p, (0, 0, 400, 200), "docs", None, proto_land, cand_land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-title", groups.get("titulo", {}).get("pixels_over") == 800, str(groups.get("titulo", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB326-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB326-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB326-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB326-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB326-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB326-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB326-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-14 documentation harness and receipt (HDB-326).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB326_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-326")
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
