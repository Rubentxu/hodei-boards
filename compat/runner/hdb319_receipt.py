#!/usr/bin/env python3
"""R9-10 conversation tab + Preguntas queue harness and receipt (HDB-319).

Extends the R9-07/R9-08 harness family (``hdb317_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the delivered Conversación regions — the
wide sheet with the Conversación tab active over HOD-101 (no questions
yet: ``conversacion``) and over HOD-103 (one pending question with its
reply panel: ``responder``) — and the Preguntas queue page
(``feedback``: pending-question cards with a Responder action back to
the sheet). Journeys ask a question in the lab copy, watch the counter
appear, answer and promote to a decision from the queue, re-read the
question, its answer and the decision link by CLI and on disk, then
resolve the last pending question and watch the counter disappear.
Negatives: a concurrent CLI answer while the reply panel is open meets
the revision-checked conflict without losing the typed text; a direct
second answer is rejected by the server and a repeated promotion
returns the same decision without duplicating it; cancelling the reply
panel (Escape stash, then Descartar) keeps the question open.

Exit-code contract (no false successes), mirroring HDB-317:

- ``0`` — harness integrity holds (references verify, seed/CLI agrees,
  both capture runs agree, journeys executed, negatives detected). The
  product verdict lives in the receipt; ``--strict-product`` also exits
  ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them): the wide
sheet itself with Conversación active — desktop ``x=[W-980,W)``,
``y=[0,H)``; mobile ``x=[0,W)``, ``y=[0,H)`` — and, for ``feedback``,
the workspace right of the rail — desktop ``x=[234,W)``, mobile
``x=[0,W)``, ``y=[0,H)`` (the rail itself is R9-02 and is excluded).

Bands and element slices inside each region derive from DOM landmarks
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

STATES = ["conversacion", "responder", "feedback"]
DETAIL_SEED_KEY = "HOD-101"
QUEUE_SEED_KEY = "HOD-103"
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
PANEL_WIDTH = 980
RAIL_WIDTH = 234


def region_box(state: str, width: int, height: int) -> tuple[int, int, int, int]:
	"""Delivered region (x0, y0, x1, y1) for a state at a viewport size."""
	if state == "feedback":
		if width <= 390:
			return (0, 0, width, height)
		return (RAIL_WIDTH, 0, width, height)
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
	if state == "feedback":
		title_top = _band_int(landmarks, "titulo", 90)
		card_top = _band_int(landmarks, "tarjeta", title_top + 60)
		return [
			("barra", 0, title_top),
			("titulo", title_top, card_top),
			("tarjeta", card_top, height),
		]
	head_bottom = _rect_bottom(landmarks.get("head"), 68)
	tabs_top = _band_int(landmarks, "tabs", head_bottom + 120)
	preg_top = _band_int(landmarks, "preguntas_titulo", tabs_top + 60)
	nueva_top = _band_int(landmarks, "nueva_label", preg_top + 140)
	coment_top = _band_int(landmarks, "comentarios_titulo", nueva_top + 120)
	foot_top = _band_int(landmarks, "foot", height)
	return [
		("cabecera", 0, head_bottom),
		("titulo", head_bottom, tabs_top),
		("pestanas", tabs_top, preg_top),
		("preguntas", preg_top, nueva_top),
		("nueva", nueva_top, coment_top),
		("comentarios", coment_top, foot_top),
		("pie", foot_top, height),
	]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	if state == "feedback":
		barra = landmarks.get("barra")
		if barra:
			points["topbar_paper"] = (barra["x"] + 12.0, barra["y"] + barra["h"] / 2.0)
		tarjeta = landmarks.get("tarjeta")
		if tarjeta:
			points["card_paper"] = (tarjeta["x"] + 6.0, tarjeta["y"] + 6.0)
		titulo = landmarks.get("titulo")
		if titulo:
			points["page_bg"] = (titulo["x"] + 4.0, max(2.0, titulo["y"] - 14.0))
	else:
		pill = landmarks.get("meta_pill")
		if pill:
			points["pill_tint"] = (pill["x"] + 3.0, pill["y"] + pill["h"] / 2.0)
		tab = landmarks.get("tab_conversacion")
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


def _one(source: dict[str, Any], key: str) -> list[Any]:
	rect = source.get(key)
	return [rect] if rect else []


def _slice_groups(state: str, proto: dict[str, Any], cand: dict[str, Any]) -> list[tuple[str, list[Any], list[Any]]]:
	"""Ordered (name, prototype rects, candidate rects) slice groups."""
	if state == "feedback":
		groups = [
			("barra", _one(proto, "barra"), _one(cand, "barra")),
			("titulo", _one(proto, "titulo"), _one(cand, "titulo")),
			("tarjeta_texto", _one(proto, "tarjeta_texto"), _one(cand, "tarjeta_texto")),
			("responder", _one(proto, "responder"), _one(cand, "responder")),
			("pregunta", _one(proto, "pregunta"), _one(cand, "pregunta")),
			("tarjeta", _one(proto, "tarjeta"), _one(cand, "tarjeta")),
		]
	else:
		groups = [
			("cabecera", _one(proto, "head"), _one(cand, "head")),
			("titulo", _one(proto, "title"), _one(cand, "title")),
			("meta", _one(proto, "meta"), _one(cand, "meta")),
			("pestanas", _one(proto, "tabs"), _one(cand, "tabs")),
			("preguntas_titulo", _one(proto, "preguntas_titulo"), _one(cand, "preguntas_titulo")),
		]
		if state == "responder":
			groups += [
				("pregunta_texto", _one(proto, "q_texto"), _one(cand, "q_texto")),
				("respuesta", _one(proto, "respuesta_label"), _one(cand, "respuesta_label")),
				("promocion", _one(proto, "promocion"), _one(cand, "promocion")),
				("tarjeta", _one(proto, "qcard"), _one(cand, "qcard")),
			]
		else:
			groups += [
				("sin_preguntas", _one(proto, "sin_preguntas"), _one(cand, "sin_preguntas")),
			]
		groups += [
			("nueva_pregunta", _one(proto, "nueva_label"), _one(cand, "nueva_label")),
			("comentarios_titulo", _one(proto, "comentarios_titulo"), _one(cand, "comentarios_titulo")),
			("sin_comentarios", _one(proto, "sin_comentarios"), _one(cand, "sin_comentarios")),
			("nuevo_comentario", _one(proto, "comentario_label"), _one(cand, "comentario_label")),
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


def region_compare319(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str = "conversacion",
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


SHEET_LANDMARK_KEYS = (
	"panel", "head", "title", "meta", "tabs", "tab_conversacion",
	"preguntas_titulo", "qcard", "q_texto", "respuesta_label", "respuesta",
	"promocion", "nueva_label", "nueva", "comentarios_titulo", "sin_preguntas",
	"sin_comentarios", "comentario_label", "comentario", "foot", "save", "discard",
)
FEEDBACK_LANDMARK_KEYS = ("barra", "titulo", "tarjeta", "tarjeta_texto", "responder", "pregunta")


def edge_compare319(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


PROTO_SHEET_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const body = document.querySelector('#tiBody');
  const strongs = body ? Array.from(body.querySelectorAll(':scope > strong')) : [];
  const qcard = body ? body.querySelector('.box.tiList') : null;
  const fields = body ? Array.from(body.querySelectorAll('.field')) : [];
  const fieldBy = (prefix) => fields.find(f => (f.textContent || '').trim().startsWith(prefix)) || null;
  const nuevaF = fieldBy('Nueva pregunta');
  const comF = fieldBy('Añadir comentario');
  const respF = qcard ? qcard.querySelector('.field') : null;
  const promLabel = qcard ? Array.from(qcard.querySelectorAll('label')).find(l => l.querySelector('input[type="checkbox"]')) : null;
  const smalls = body ? Array.from(body.querySelectorAll(':scope > small')) : [];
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
    tab_conversacion: rect(tabs ? Array.from(tabs.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith('Conversación')) : null),
    preguntas_titulo: rect(strongs.find(s => (s.textContent || '').trim() === 'Preguntas y decisiones') || null),
    qcard: rect(qcard),
    q_texto: rect(qcard ? qcard.querySelector(':scope > strong') : null),
    respuesta_label: rect(respF),
    respuesta: rect(respF ? respF.querySelector('textarea') : null),
    promocion: rect(promLabel),
    nueva_label: rect(nuevaF),
    nueva: rect(nuevaF ? nuevaF.querySelector('textarea') : null),
    comentarios_titulo: rect(strongs.find(s => (s.textContent || '').trim() === 'Comentarios') || null),
    sin_preguntas: rect(smalls.find(s => (s.textContent || '').includes('No hay preguntas')) || null),
    sin_comentarios: rect(smalls.find(s => (s.textContent || '').includes('Sin comentarios')) || null),
    comentario_label: rect(comF),
    comentario: rect(comF ? comF.querySelector('textarea') : null),
    foot: rect(foot),
    save: rect(foot ? foot.querySelector('.main') : null),
    discard: rect(footBtn('Descartar')),
  };
}
"""

CAND_SHEET_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const panel = byId('studio-task-panel');
  const stack = panel ? panel.querySelector('.studio-task-stack') : null;
  const strongs = stack ? Array.from(stack.querySelectorAll(':scope > strong')) : [];
  const qcard = panel ? panel.querySelector('[data-testid^="studio-question-"]') : null;
  const qid = qcard ? qcard.getAttribute('data-testid').replace('studio-question-', '') : null;
  const ans = qid ? byId(`studio-answer-${qid}`) : null;
  const prom = qid ? byId(`studio-promote-${qid}`) : null;
  const empties = stack ? Array.from(stack.querySelectorAll('small.studio-task-conv-empty')) : [];
  return {
    panel: rect(panel),
    head: rect(panel ? panel.querySelector('.studio-task-head') : null),
    title: rect(byId('studio-task-title')),
    meta: rect(panel ? panel.querySelector('.studio-task-meta') : null),
    meta_pill: rect(panel ? panel.querySelector('.studio-task-meta .studio-task-pill') : null),
    tabs: rect(panel ? panel.querySelector('.studio-task-tabs') : null),
    tab_conversacion: rect(byId('studio-tab-conversación')),
    preguntas_titulo: rect(strongs.find(s => (s.textContent || '').trim() === 'Preguntas y decisiones') || null),
    qcard: rect(qcard),
    q_texto: rect(qcard ? qcard.querySelector(':scope > strong') : null),
    respuesta_label: rect(ans ? ans.closest('label') : null),
    respuesta: rect(ans),
    promocion: rect(prom ? prom.closest('label') : null),
    nueva_label: rect(byId('studio-new-question') ? byId('studio-new-question').closest('label') : null),
    nueva: rect(byId('studio-new-question')),
    comentarios_titulo: rect(strongs.find(s => (s.textContent || '').trim() === 'Comentarios') || null),
    sin_preguntas: rect(empties.find(s => (s.textContent || '').includes('No hay preguntas')) || null),
    sin_comentarios: rect(empties.find(s => (s.textContent || '').includes('Sin comentarios')) || null),
    comentario_label: rect(byId('studio-new-comment') ? byId('studio-new-comment').closest('label') : null),
    comentario: rect(byId('studio-new-comment')),
    foot: rect(panel ? panel.querySelector('.studio-task-foot') : null),
    save: rect(byId('studio-task-save')),
    discard: rect(byId('studio-task-discard')),
  };
}
"""

PROTO_FEEDBACK_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const card = document.querySelector('#workspace .box');
  return {
    barra: rect(document.querySelector('#topbar')),
    titulo: rect(document.querySelector('#workspace h1')),
    tarjeta: rect(card),
    tarjeta_texto: rect(card ? card.querySelector('.row') : null),
    responder: rect(card ? Array.from(card.querySelectorAll('button')).find(b => (b.textContent || '').includes('Responder')) : null),
    pregunta: rect(card ? card.querySelector('p') : null),
  };
}
"""

CAND_FEEDBACK_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const card = document.querySelector('[data-testid^="studio-feedback-card-"]');
  return {
    barra: rect(document.querySelector('[data-testid="studio-topbar"]')),
    titulo: rect(document.querySelector('.studio-board-header-row h1')),
    tarjeta: rect(card),
    tarjeta_texto: rect(card ? card.querySelector('.studio-row') : null),
    responder: rect(card ? card.querySelector('button') : null),
    pregunta: rect(card ? card.querySelector('p') : null),
  };
}
"""


def _proto_open_conversacion(page: Any) -> None:
	page.locator(".taskcard .tasktitle").first.click(timeout=10000)
	page.wait_for_selector("#tiTitle", timeout=10000)
	page.locator('#tiTabs button', has_text="Conversación").first.click(timeout=10000)
	page.wait_for_selector("#tiBody textarea", timeout=10000)
	page.wait_for_timeout(800)


def _proto_open_feedback(page: Any) -> None:
	# The rail is hidden at mobile widths; the prototype's own navigation
	# entry point is the same action the rail button runs.
	page.evaluate("go('feedback', 1)")
	page.wait_for_selector("#workspace .box p", timeout=10000)
	page.wait_for_timeout(800)


def _proto_open_responder(page: Any) -> None:
	_proto_open_feedback(page)
	page.locator('#workspace .box button', has_text="Responder").first.click(timeout=10000)
	page.wait_for_selector("#tiTitle", timeout=10000)
	page.wait_for_selector("#tiBody textarea", timeout=10000)
	page.wait_for_timeout(800)


def _reference_path(kit_root: Path, state: str, width: int) -> Path:
	if state == "responder":
		return kit_root / "referencia" / "estados" / f"{state}-{width}.png"
	return kit_root / "referencia" / "pantallas" / f"{state}-{width}.png"


def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
	"""Render the kit prototype states locally: landmarks and raster check."""
	html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
	outdir = workdir / "proto-local"
	outdir.mkdir(parents=True, exist_ok=True)
	landmarks: dict[str, Any] = {}
	screenshots: dict[str, Path] = {}
	openers = {
		"conversacion": (_proto_open_conversacion, PROTO_SHEET_LANDMARKS_JS),
		"responder": (_proto_open_responder, PROTO_SHEET_LANDMARKS_JS),
		"feedback": (_proto_open_feedback, PROTO_FEEDBACK_LANDMARKS_JS),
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
		cmp_result = region_compare319(reference, shot, box, state)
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


def _open_candidate_conversacion(page: Any, allocated_id: str) -> None:
	_open_candidate_detalle(page, allocated_id)
	page.locator('[data-testid="studio-tab-conversación"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-new-question"]', timeout=10000)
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
	if state == "feedback":
		interactive = {"responder", "titulo"}
	else:
		interactive = {"title", "tabs", "tab_conversacion", "nueva", "comentario", "save", "discard",
		               "respuesta"}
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
	"""Capture the nine Visual.csv R9-10 cases (3 states x 3 sizes)."""
	cases: list[dict[str, Any]] = []
	outdir = runs_dir / run_label
	outdir.mkdir(parents=True, exist_ok=True)
	detail_id = allocated[DETAIL_SEED_KEY]
	queue_id = allocated[QUEUE_SEED_KEY]
	landmark_js = {"conversacion": CAND_SHEET_LANDMARKS_JS, "responder": CAND_SHEET_LANDMARKS_JS,
	               "feedback": CAND_FEEDBACK_LANDMARKS_JS}
	edge_keys = {"conversacion": SHEET_LANDMARK_KEYS, "responder": SHEET_LANDMARK_KEYS,
	             "feedback": FEEDBACK_LANDMARK_KEYS}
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
			if state == "feedback":
				page.goto(server.address + "/projects/hod/board?needsFeedback=true")
				page.wait_for_selector(f'[data-testid="studio-feedback-card-{queue_id}"]', timeout=30000)
				page.wait_for_timeout(1100)
			elif state == "responder":
				page.goto(server.address + "/projects/hod/board?needsFeedback=true")
				page.wait_for_selector(f'[data-testid="studio-feedback-responder-{queue_id}"]', timeout=30000)
				page.wait_for_timeout(900)
				page.locator(f'[data-testid="studio-feedback-responder-{queue_id}"]').click(timeout=10000)
				page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
				page.wait_for_selector('[data-testid^="studio-answer-"]', timeout=10000)
				page.wait_for_timeout(900)
			else:
				page.goto(server.address + "/projects/hod/board")
				page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
				page.wait_for_timeout(1100)
				_open_candidate_conversacion(page, detail_id)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			cand_landmarks = page.evaluate(landmark_js[state])
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(state, proto_landmarks, height)
			reference = _reference_path(kit_root, state, width)
			box = region_box(state, width, height)
			pixels = region_compare319(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
			edges = edge_compare319(proto_landmarks, cand_landmarks, width, edge_keys[state])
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


QUESTION_101 = "¿Qué destino tiene la propuesta si la revisión lo rechaza?"
ANSWER_103 = "La tarjeta que abrió la ficha recupera el foco al cerrarla."
CANCEL_TEXT = "Respuesta que se cancela desde el panel."
CONFLICT_DRAFT = "Respuesta tecleada en la ficha durante el conflicto."
CONFLICT_CLI = "Respuesta guardada por CLI durante el conflicto."
QUESTION_101_Q2 = "¿Qué ocurre con la propuesta si se archiva la tarea?"
ANSWER_101_Q2 = "Queda archivada con la tarea y conserva su identificador."
COMMENT_101 = "Comentario desde Conversación tras el conflicto."
PROMO_FAIL_QUESTION = "¿Qué decisión se crea si la promoción falla al primer intento?"
PROMO_FAIL_ANSWER = "La del reintento en el mismo panel, sin reescribir la respuesta."


def _cli_decision_view(binary: Path, project_dir: Path, decision_id: str) -> dict[str, Any]:
	proc = subprocess.run(
		[str(binary), "decision", "view", decision_id, "--json"],
		cwd=str(project_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
		text=True, check=False, timeout=60,
	)
	if proc.returncode != 0:
		raise RuntimeError(f"decision view {decision_id} failed: {(proc.stdout + proc.stderr)[:300]}")
	payload = json.loads(proc.stdout[proc.stdout.index("{"):])
	return payload["decision"]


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
	"""Real R9-10 journeys over Conversación and the Preguntas queue."""
	results: dict[str, Any] = {}
	mcp = McpClient(binary, project_dir)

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

	def questions_of(cli: dict[str, Any]) -> list[dict[str, Any]]:
		return list(cli.get("questions") or [])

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

	def open_task(seed_key: str) -> str:
		task_id = allocated[seed_key]
		_open_candidate_detalle(page, task_id)
		return task_id

	def open_conversacion(seed_key: str) -> str:
		task_id = open_task(seed_key)
		page.locator('[data-testid="studio-tab-conversación"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-new-question"]', timeout=10000)
		page.wait_for_timeout(500)
		return task_id

	def close_panel() -> None:
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=15000)
		page.wait_for_timeout(500)

	def tab_label() -> str:
		return (page.locator('[data-testid="studio-tab-conversación"]').text_content() or "").strip()

	def rail_preguntas_text() -> str:
		return str(page.evaluate("""() => {
		  const a = Array.from(document.querySelectorAll('a')).find(x => (x.textContent || '').includes('Preguntas'));
		  return a ? (a.textContent || '').trim().replace(/\\s+/g, ' ') : '';
		}"""))

	def save_and_close() -> None:
		page.locator('[data-testid="studio-task-save"]').click(timeout=10000)
		close_panel()

	# AC2 half 1: ask a question from Conversación; the counter appears on
	# the tab and in the rail, and only HOD-101's file changes.
	def journey_preguntar() -> dict[str, Any]:
		task_id = allocated["HOD-101"]
		other_id = allocated["HOD-103"]
		before_cli = cli_view(task_id)
		assert questions_of(before_cli) == [], questions_of(before_cli)
		assert list(before_cli.get("comments") or []) == []
		before_disk = disk_state(task_id)
		other_before = disk_state(other_id)
		open_conversacion("HOD-101")
		panel_text = page.locator('[data-testid="studio-task-panel"]').inner_text()
		assert "No hay preguntas todavía." in panel_text, panel_text[:400]
		assert "•" not in tab_label(), tab_label()
		page.locator('[data-testid="studio-new-question"]').fill(QUESTION_101)
		save_and_close()
		after_cli = cli_view(task_id)
		qs = questions_of(after_cli)
		assert len(qs) == 1, qs
		assert qs[0].get("index") == 1, qs
		assert qs[0].get("body") == QUESTION_101, qs
		assert not qs[0].get("answer"), qs
		assert qs[0].get("author") == "Ilargia", qs
		after_disk = disk_state(task_id)
		assert f"> {QUESTION_101}" in after_disk["text"], after_disk["text"][-600:]
		assert after_disk["sha256"] != before_disk["sha256"]
		other_after = disk_state(other_id)
		assert other_after["sha256"] == other_before["sha256"], "HOD-103 changed while asking on HOD-101"
		open_conversacion("HOD-101")
		assert "•" in tab_label(), tab_label()
		card_text = page.locator('[data-testid="studio-question-1"]').inner_text()
		assert QUESTION_101 in card_text, card_text
		label_with_counter = tab_label()
		rail = rail_preguntas_text()
		page.keyboard.press("Escape")
		close_panel()
		return {"task_id": task_id, "question": qs[0],
		        "disk_before_sha256": before_disk["sha256"], "disk_after_sha256": after_disk["sha256"],
		        "other_task_sha_unchanged": other_after["sha256"] == other_before["sha256"],
		        "tab_label_with_counter": label_with_counter,
		        "rail_preguntas_after_ask": rail}

	# AC3 half 2: cancelling the reply panel keeps the question open — the
	# Escape stash preserves the typed draft in the tab, Descartar drops
	# it, and the server record and counter never move.
	def journey_cancelar() -> dict[str, Any]:
		task_id = allocated["HOD-103"]
		before_disk = disk_state(task_id)
		before_cli = cli_view(task_id)
		assert len(questions_of(before_cli)) == 1 and not questions_of(before_cli)[0].get("answer")
		open_conversacion("HOD-103")
		page.locator('[data-testid="studio-answer-1"]').fill(CANCEL_TEXT)
		close_method = "escape"
		page.keyboard.press("Escape")
		try:
			close_panel()
		except Exception:
			close_method = "close_button_after_escape_missed"
			page.locator('[data-testid="studio-task-close"]').click(timeout=10000)
			close_panel()
		mid_cli = cli_view(task_id)
		assert not questions_of(mid_cli)[0].get("answer"), questions_of(mid_cli)
		assert disk_state(task_id)["sha256"] == before_disk["sha256"]
		open_conversacion("HOD-103")
		restored = page.locator('[data-testid="studio-answer-1"]').input_value()
		assert restored == CANCEL_TEXT, f"stash draft lost: {restored!r}"
		assert "•" in tab_label(), tab_label()
		page.locator('[data-testid="studio-task-discard"]').click(timeout=10000)
		page.get_by_role("button", name="Discard changes").click(timeout=10000)
		close_panel()
		after_cli = cli_view(task_id)
		assert not questions_of(after_cli)[0].get("answer"), questions_of(after_cli)
		assert disk_state(task_id)["sha256"] == before_disk["sha256"]
		open_conversacion("HOD-103")
		cleared = page.locator('[data-testid="studio-answer-1"]').input_value()
		assert cleared == "", f"discarded draft survived: {cleared!r}"
		assert "•" in tab_label(), tab_label()
		rail = rail_preguntas_text()
		page.keyboard.press("Escape")
		close_panel()
		return {"task_id": task_id, "close_method": close_method,
		        "disk_sha_unchanged": disk_state(task_id)["sha256"] == before_disk["sha256"],
		        "draft_restored_after_escape": restored == CANCEL_TEXT,
		        "question_still_open_after_discard": not questions_of(after_cli)[0].get("answer"),
		        "rail_preguntas_after_cancel": rail}

	# AC2 half 2: from the Preguntas queue, Responder returns to the sheet
	# on Conversación; answering with the promote option creates exactly
	# one decision, linked from the resolved question, and nothing else
	# on disk moves.
	def journey_responder_promover() -> dict[str, Any]:
		task_id = allocated["HOD-103"]
		detail_id = allocated["HOD-101"]
		before_tree = _tree_snapshot(project_dir)
		page.goto(server.address + "/projects/hod/board?needsFeedback=true")
		page.wait_for_selector(f'[data-testid="studio-feedback-card-{task_id}"]', timeout=15000)
		page.wait_for_selector(f'[data-testid="studio-feedback-card-{detail_id}"]', timeout=15000)
		queue_text = page.locator("body").inner_text()
		assert "¿Qué elemento recupera el foco al cerrar la ficha?" in queue_text, queue_text[:600]
		page.locator(f'[data-testid="studio-feedback-responder-{task_id}"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
		page.wait_for_selector('[data-testid="studio-answer-1"]', timeout=10000)
		page.wait_for_timeout(600)
		active_tab = page.evaluate("""() => {
		  const b = document.querySelector('[data-testid="studio-tab-conversación"]');
		  return b ? b.getAttribute('aria-pressed') : null;
		}""")
		assert active_tab == "true", f"queue Responder did not land on Conversación: {active_tab}"
		assert page.locator('[data-testid="studio-answer-1"]').input_value() == ""
		page.locator('[data-testid="studio-answer-1"]').fill(ANSWER_103)
		page.locator('[data-testid="studio-promote-1"]').check()
		save_and_close()
		after_tree = _tree_snapshot(project_dir)
		changed = sorted(k for k in set(before_tree) | set(after_tree) if before_tree.get(k) != after_tree.get(k))
		added = sorted(k for k in after_tree if k not in before_tree)
		removed = sorted(k for k in before_tree if k not in after_tree)
		after_cli = cli_view(task_id)
		qs = questions_of(after_cli)
		assert len(qs) == 1, qs
		answer = qs[0].get("answer") or {}
		assert answer.get("body") == ANSWER_103, qs
		decision_id = qs[0].get("decisionId")
		assert isinstance(decision_id, str) and decision_id, qs
		decision = _cli_decision_view(binary, project_dir, decision_id)
		assert decision.get("id") == decision_id, decision
		assert decision.get("title") == qs[0].get("body"), decision.get("title")
		assert ANSWER_103 in str(decision.get("content") or ""), str(decision.get("content"))[:400]
		task_disk = disk_state(task_id)
		assert f"Decision: {decision_id}" in task_disk["text"], task_disk["text"][-800:]
		decision_files = [k for k in added if "/decisions/" in k]
		assert len(decision_files) == 1, {"changed": changed, "added": added, "removed": removed}
		decision_raw = (project_dir / decision_files[0]).read_text(encoding="utf-8", errors="replace")
		assert ANSWER_103 in decision_raw, decision_raw[:600]
		assert task_id in decision_raw, decision_raw[:600]
		changed_non_decision = [k for k in changed if k not in decision_files]
		assert len(changed_non_decision) == 1 and changed_non_decision[0].endswith(".md"), changed
		assert task_id.split("-")[0].lower() in changed_non_decision[0], changed
		assert removed == [], removed
		mcp_text = mcp.task_view_text(task_id)
		mcp_contains = {probe: (probe in mcp_text) for probe in (ANSWER_103, decision_id)}
		assert all(mcp_contains.values()), mcp_contains
		goto_board()
		open_conversacion("HOD-103")
		panel_text = page.locator('[data-testid="studio-task-panel"]').inner_text()
		assert ANSWER_103 in panel_text, panel_text[:600]
		assert f"Decisión vinculada · {decision_id}" in panel_text, panel_text[:600]
		assert "•" not in tab_label(), tab_label()
		rail = rail_preguntas_text()
		page.keyboard.press("Escape")
		close_panel()
		return {"task_id": task_id, "decision_id": decision_id,
		        "decision_title": decision.get("title"), "answer_author": answer.get("author"),
		        "disk_changed": changed, "disk_added": added, "disk_removed": removed,
		        "task_file_sha256_before": before_tree.get(changed_non_decision[0]),
		        "task_file_sha256_after": after_tree.get(changed_non_decision[0]),
		        "mcp_contains": mcp_contains, "rail_preguntas_after_promote": rail}

	# AC3 half 1 (UI): a CLI answer landing while the reply panel is open
	# meets the revision check on Guardar — conflict shown, typed text
	# preserved in the panel, CLI answer never overwritten.
	def journey_concurrencia() -> dict[str, Any]:
		goto_board()
		task_id = allocated["HOD-101"]
		opened_id = open_conversacion("HOD-101")
		assert opened_id == task_id
		page.locator('[data-testid="studio-answer-1"]').fill(CONFLICT_DRAFT)
		proc = subprocess.run([str(binary), "task", "answer", task_id, "1", CONFLICT_CLI],
		                      cwd=str(project_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
		                      text=True, timeout=60)
		assert proc.returncode == 0, (proc.stdout + proc.stderr)[:300]
		page.locator('[data-testid="studio-task-save"]').click(timeout=10000)
		page.wait_for_selector(".studio-task-conflict", timeout=15000)
		page.wait_for_timeout(600)
		conflict_text = (page.locator(".studio-task-conflict").text_content() or "").strip()
		assert "La versión guardada cambió" in conflict_text, conflict_text
		preserved = page.locator('[data-testid="studio-answer-1"]').input_value()
		assert preserved == CONFLICT_DRAFT, f"typed text lost in conflict: {preserved!r}"
		cli_mid = cli_view(task_id)
		cli_answer = (questions_of(cli_mid)[0].get("answer") or {}).get("body")
		assert cli_answer == CONFLICT_CLI, cli_answer
		page.locator('[data-testid="studio-task-discard"]').click(timeout=10000)
		page.get_by_role("button", name="Discard changes").click(timeout=10000)
		close_panel()
		after_cli = cli_view(task_id)
		final_answer = (questions_of(after_cli)[0].get("answer") or {}).get("body")
		assert final_answer == CONFLICT_CLI, final_answer
		return {"task_id": task_id, "conflict_text": conflict_text,
		        "typed_text_preserved_in_panel": preserved == CONFLICT_DRAFT,
		        "cli_answer_kept_after_discard": final_answer}

	# AC2 tail: asking once more and resolving the last pending question
	# (with a comment in the same save) removes the counter everywhere
	# and the queue empties; the board context survives the round trip.
	def journey_ultima() -> dict[str, Any]:
		goto_board()
		task_id = allocated["HOD-101"]
		open_conversacion("HOD-101")
		assert "•" not in tab_label(), tab_label()
		page.locator('[data-testid="studio-new-question"]').fill(QUESTION_101_Q2)
		save_and_close()
		mid_cli = cli_view(task_id)
		qs_mid = questions_of(mid_cli)
		assert len(qs_mid) == 2 and not qs_mid[1].get("answer"), qs_mid
		open_conversacion("HOD-101")
		assert "•" in tab_label(), tab_label()
		rail_with = rail_preguntas_text()
		assert "1" in rail_with, rail_with
		page.locator('[data-testid="studio-answer-2"]').fill(ANSWER_101_Q2)
		page.locator('[data-testid="studio-new-comment"]').fill(COMMENT_101)
		save_and_close()
		after_cli = cli_view(task_id)
		qs = questions_of(after_cli)
		assert (qs[1].get("answer") or {}).get("body") == ANSWER_101_Q2, qs
		assert not qs[1].get("decisionId"), qs
		comments = list(after_cli.get("comments") or [])
		assert comments and comments[-1].get("body") == COMMENT_101, comments
		open_conversacion("HOD-101")
		assert "•" not in tab_label(), tab_label()
		panel_text = page.locator('[data-testid="studio-task-panel"]').inner_text()
		assert ANSWER_101_Q2 in panel_text and COMMENT_101 in panel_text, panel_text[:800]
		rail_after = rail_preguntas_text()
		assert rail_after == "Preguntas", f"counter chip survived at zero: {rail_after!r}"
		page.keyboard.press("Escape")
		close_panel()
		page.goto(server.address + "/projects/hod/board?needsFeedback=true")
		page.wait_for_timeout(1500)
		body_text = page.locator("body").inner_text()
		assert "No hay elementos pendientes" in body_text, body_text[:600]
		assert page.locator('[data-testid^="studio-feedback-responder-"]').count() == 0
		page.goto(server.address + "/projects/hod/board")
		page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
		page.wait_for_timeout(900)
		open_conversacion("HOD-101")
		page.keyboard.press("Escape")
		close_panel()
		return {"task_id": task_id, "rail_with_last_pending": rail_with,
		        "rail_after_last_resolved": rail_after,
		        "comment_author": comments[-1].get("author"),
		        "queue_empty_text_present": "No hay elementos pendientes" in body_text}

	# AC3 half 3 (HDB-319 review correction): the sequential save lands
	# the answer and then the promotion fails (forced for real here by
	# aborting the promote-answer request at the browser network layer,
	# so no decision is created on the first Guardar). The retry in the
	# same panel must promote without rewriting the answer and without
	# resending it (a resend would meet the server 400 for an already
	# answered question and abort before promoting), creating exactly
	# one decision with the saved answer as its body.
	def journey_promocion_fallida() -> dict[str, Any]:
		goto_board()
		task_id = allocated["HOD-101"]
		decisions_dir = project_dir / "backlog" / "decisions"
		before_decisions = sorted(p.name for p in decisions_dir.glob("*.md")) if decisions_dir.is_dir() else []
		open_conversacion("HOD-101")
		page.locator('[data-testid="studio-new-question"]').fill(PROMO_FAIL_QUESTION)
		save_and_close()
		mid_cli = cli_view(task_id)
		qs_mid = questions_of(mid_cli)
		assert len(qs_mid) == 3 and not qs_mid[2].get("answer") and not qs_mid[2].get("decisionId"), qs_mid
		open_conversacion("HOD-101")
		page.locator('[data-testid="studio-answer-3"]').fill(PROMO_FAIL_ANSWER)
		page.locator('[data-testid="studio-promote-3"]').check()
		fail_flags = {"abort": True}

		def _promote_gate(route: Any, request: Any) -> None:
			if fail_flags["abort"]:
				route.abort(error_code="failed")
			else:
				route.continue_()

		page.route("**/promote-answer", _promote_gate)
		try:
			page.locator('[data-testid="studio-task-save"]').click(timeout=10000)
			page.wait_for_timeout(1200)
			# The first Guardar must leave the panel open with the answer
			# already saved on disk and no decision created.
			saved_cli = None
			for _ in range(20):
				candidate_cli = cli_view(task_id)
				q3 = (questions_of(candidate_cli) or [None, None, {}])[2] or {}
				if (q3.get("answer") or {}).get("body") == PROMO_FAIL_ANSWER:
					saved_cli = candidate_cli
					break
				page.wait_for_timeout(500)
			assert saved_cli is not None, questions_of(cli_view(task_id))
			q3_saved = questions_of(saved_cli)[2]
			assert not q3_saved.get("decisionId"), q3_saved
			assert page.locator('[data-testid="studio-task-panel"]').count() == 1
			decisions_after_failure = sorted(p.name for p in decisions_dir.glob("*.md")) if decisions_dir.is_dir() else []
			assert decisions_after_failure == before_decisions, (before_decisions, decisions_after_failure)
			panel_text_after_failure = page.locator('[data-testid="studio-task-panel"]').inner_text()
			answer_textarea_value = ""
			if page.locator('[data-testid="studio-answer-3"]').count() == 1:
				answer_textarea_value = page.locator('[data-testid="studio-answer-3"]').input_value()
			promote_checked_after_failure = page.locator('[data-testid="studio-promote-3"]').is_checked() if page.locator('[data-testid="studio-promote-3"]').count() == 1 else None
			no_rewrite_needed = answer_textarea_value == PROMO_FAIL_ANSWER or PROMO_FAIL_ANSWER in panel_text_after_failure
			assert no_rewrite_needed, panel_text_after_failure[:600]
			fail_flags["abort"] = False
			page.locator('[data-testid="studio-task-save"]').click(timeout=10000)
			close_panel()
		finally:
			fail_flags["abort"] = False
			try:
				page.unroute("**/promote-answer", _promote_gate)
			except Exception:
				pass
		after_cli = cli_view(task_id)
		qs = questions_of(after_cli)
		q3 = qs[2]
		assert (q3.get("answer") or {}).get("body") == PROMO_FAIL_ANSWER, qs
		decision_id = q3.get("decisionId")
		assert isinstance(decision_id, str) and decision_id, qs
		decision = _cli_decision_view(binary, project_dir, decision_id)
		assert decision.get("title") == PROMO_FAIL_QUESTION, decision.get("title")
		assert PROMO_FAIL_ANSWER in str(decision.get("decision") or decision.get("content") or ""), str(decision)[:400]
		decisions_after = sorted(p.name for p in decisions_dir.glob("*.md")) if decisions_dir.is_dir() else []
		assert len(decisions_after) == len(before_decisions) + 1, (before_decisions, decisions_after)
		open_conversacion("HOD-101")
		panel_text = page.locator('[data-testid="studio-task-panel"]').inner_text()
		assert f"Decisión vinculada · {decision_id}" in panel_text, panel_text[:600]
		page.keyboard.press("Escape")
		close_panel()
		return {"task_id": task_id, "question_index": 3,
		        "first_attempt": {"answer_saved": True, "decision_created": False,
		                          "decisions_unchanged": decisions_after_failure == before_decisions,
		                          "panel_stayed_open": True,
		                          "promote_checked_after_failure": promote_checked_after_failure,
		                          "answer_textarea_retained": answer_textarea_value == PROMO_FAIL_ANSWER,
		                          "no_rewrite_needed": no_rewrite_needed},
		        "decision_id": decision_id,
		        "decision_files_before": before_decisions,
		        "decision_files_after": decisions_after}

	# Expediente remains the named reserved slot (R9-11); Conversación is
	# delivered and never renders the old slot text.
	def journey_reservada() -> dict[str, Any]:
		goto_board()
		open_conversacion("HOD-101")
		assert page.locator('[data-testid="studio-slot-conversacion"]').count() == 0
		assert page.locator('[data-testid="studio-new-question"]').count() == 1
		page.locator('[data-testid="studio-tab-expediente"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-slot-expediente"]', timeout=10000)
		seen = (page.locator('[data-testid="studio-slot-expediente"]').text_content() or "").strip()
		assert "R9-11" in seen, seen
		page.keyboard.press("Escape")
		close_panel()
		return {"slots": {"studio-slot-expediente": seen, "conversacion_slot_absent": True}}

	# Classic fallback: with Studio navigation off there is no sheet and
	# no queue surface.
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

	record("preguntar_y_contador", journey_preguntar)
	record("negativo_cancelar_mantiene_abierta", journey_cancelar)
	record("responder_y_promover_desde_cola", journey_responder_promover)
	record("negativo_concurrencia_409", journey_concurrencia)
	record("ultima_pregunta_contador_cero", journey_ultima)
	record("negativo_promocion_fallida_reintento", journey_promocion_fallida)
	record("pestana_expediente_reservada", journey_reservada)
	record("fallback_clasico", journey_classic_fallback)
	results["_page_errors"] = page_errors[:10]
	context.close()
	mcp.close()
	return results


def conversacion_dump(server: WsServer, binary: Path, project_dir: Path,
                      allocated: dict[str, str]) -> dict[str, Any]:
	"""Raw API + CLI dump of the seeded conversation state (pristine copy).

	Captured before any journey mutates the copy, so the receipt carries
	the measured questions/comments the Conversación tab renders.
	"""
	out: dict[str, Any] = {}
	for seed_key in (DETAIL_SEED_KEY, QUEUE_SEED_KEY):
		task_id = allocated[seed_key]
		with urllib.request.urlopen(
			server.address + f"/projects/hod/api/task/{task_id}", timeout=20
		) as resp:
			api_task = json.loads(resp.read().decode("utf-8"))
		cli = cli_task_view(binary, project_dir, task_id)
		fields = ("id", "title", "questions", "comments")
		out[seed_key] = {
			"allocated_id": task_id,
			"api": {k: api_task.get(k) for k in fields if k in api_task},
			"cli": {k: cli.get(k) for k in fields if k in cli},
		}
	return out


def api_negatives(server: WsServer, binary: Path, project_dir: Path,
                  allocated: dict[str, str]) -> dict[str, Any]:
	"""Direct API negatives after the journeys (HOD-103 answered+promoted).

	- A second answer on the resolved question is rejected by the server
	  (already answered) and never overwrites the recorded answer.
	- A repeated promotion returns the same decision (idempotent link),
	  creating no second decision file.
	- A stale-revision title update still answers 409 TASK_CHANGED.
	"""
	out: dict[str, Any] = {}
	queue_id = allocated[QUEUE_SEED_KEY]
	before_cli = cli_task_view(binary, project_dir, queue_id)
	before_qs = list(before_cli.get("questions") or [])
	decision_id_before = before_qs[0].get("decisionId") if before_qs else None
	decisions_dir = project_dir / "backlog" / "decisions"
	decision_files_before = sorted(p.name for p in decisions_dir.glob("*.md")) if decisions_dir.is_dir() else []

	def put(path: str, body: dict[str, Any]) -> dict[str, Any]:
		req = urllib.request.Request(
			server.address + path,
			data=json.dumps(body).encode("utf-8"),
			headers={"Content-Type": "application/json"},
			method="PUT",
		)
		try:
			with urllib.request.urlopen(req, timeout=20) as resp:
				return {"http_status": resp.status, "body": resp.read().decode("utf-8", "replace")[:800]}
		except urllib.error.HTTPError as exc:
			return {"http_status": exc.code, "body": exc.read().decode("utf-8", "replace")[:800]}

	def post(path: str, body: dict[str, Any]) -> dict[str, Any]:
		req = urllib.request.Request(
			server.address + path,
			data=json.dumps(body).encode("utf-8"),
			headers={"Content-Type": "application/json"},
			method="POST",
		)
		try:
			with urllib.request.urlopen(req, timeout=20) as resp:
				return {"http_status": resp.status, "body": resp.read().decode("utf-8", "replace")[:1200]}
		except urllib.error.HTTPError as exc:
			return {"http_status": exc.code, "body": exc.read().decode("utf-8", "replace")[:800]}

	second_answer = put(f"/projects/hod/api/tasks/{queue_id}", {
		"answerQuestion": {"index": 1, "body": "Segunda respuesta que no debe guardar el servidor."},
	})
	out["second_answer_attempt"] = second_answer
	again = post(f"/projects/hod/api/tasks/{queue_id}/promote-answer", {
		"index": 1,
		"title": str(before_qs[0].get("body") or ""),
		"decision": str((before_qs[0].get("answer") or {}).get("body") or ""),
	})
	out["repeat_promote_attempt"] = again
	repeat_decision_id = None
	try:
		repeat_decision_id = json.loads(again["body"]).get("id")
	except Exception:  # noqa: BLE001
		pass
	out["repeat_promote_decision_id"] = repeat_decision_id
	stale = put(f"/projects/hod/api/tasks/{queue_id}", {
		"title": "Titulo con revision obsoleta", "expectedRevision": "0" * 64,
	})
	out["stale_revision_update"] = stale
	after_cli = cli_task_view(binary, project_dir, queue_id)
	after_qs = list(after_cli.get("questions") or [])
	decision_files_after = sorted(p.name for p in decisions_dir.glob("*.md")) if decisions_dir.is_dir() else []
	out["queue_after"] = {
		"questions": after_qs,
		"decision_files_before": decision_files_before,
		"decision_files_after": decision_files_after,
	}
	out["decision_id_before_negatives"] = decision_id_before
	return out


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-319" not in line]
	return "\n".join(lines)


EXCEPTIONS = [
	"Regiones entregadas = la hoja con Conversacion activa (conversacion/responder, R9-10) y el workspace de Preguntas (feedback, R9-10 cola). El rail es R9-02 y queda fuera; la barra superior entra en la region feedback y su coste se mide en el slice barra (excepcion 3). La pestana Expediente (R9-11) sigue siendo slot nombrado y «Proponer cambio» queda reservado a R9-20 como en HDB-314.",
	"Pildora de revision (misma excepcion que HDB-314/317): el producto no almacena un contador de revisiones; la hoja muestra «Revision <sha256[:8]>» con la huella real del fichero frente al «Revision 1» del prototipo. Coste medido en el slice meta de conversacion/responder: dentro del rect de la pildora del prototipo solo difieren unas decenas de px de glifo; el resto del slice (mas de 1300 px) es la franja de ensanchamiento de la pildora mas ancha del candidato y el texto «Esc conserva…» desplazado, con la misma causa raiz heredada. El rect meta_pill no forma parte de edge_deltas (la afirmacion de bordes 0,0 cubre solo los rects de SHEET_LANDMARK_KEYS).",
	"Pildora de ambito de la barra superior: «Modo local» (candidato, HDB-310) frente a «Demo local» (prototipo) dentro de la region feedback, mas los iconos fantasma de la derecha (x=1200-1299 a 1440; x=200-299 a 390) donde el candidato pinta botones con borde. Coste medido en el slice barra: 148 px = 118 de la pildora + 30 de los iconos, en los tres tamanos; el resto de la barra coincide.",
	"«Decision vinculada» muestra el ID de la decision (decision-N) en vez de su titulo: el payload de la tarea no trae el titulo y el estado ya-asistido-promovido no tiene fila en Visual.csv; el enlace verificable por CLI es el ID. Sin coste en las regiones entregadas.",
	"Lector de pantalla real: NOT_RUN (sin lector de pantalla en el entorno; queda la evidencia de foco, teclado y ARIA de los recorridos).",
	"Pintura del anillo de foco: NOT_RUN como afirmacion pixel; la regla :focus-visible heredada no se aserta en raster.",
]

NOT_RUN = [
	"lector de pantalla real (sin SR en el entorno; evidencia de foco/teclado/ARIA en journeys)",
	"pintura del anillo de foco (regla heredada, sin afirmacion pixel)",
	"conversacion en modo creacion: los campos quedan deshabilitados hasta que la tarea existe (sin contrato de creacion con pregunta)",
	"seccion clasica de preguntas fuera de Studio: intacta (sin preferencia Studio), no reejercitada mas alla del fallback sin Studio",
	"expediente (R9-11): slot reservado nombrado, fuera de alcance",
	"propuestas: reservado a R9-20 (sin endpoint de lista; el boton declara el alcance)",
]

RISKS = [
	"El guardado de Conversacion es secuencial por pieza (respuesta, promocion, pregunta, comentario) con revision comprobada en cada escritura: si un paso falla tras guardar otros, los guardados quedan y los borradores restantes se conservan en el panel. La no-duplicacion al reintentar esta probada solo para la respuesta (el servidor la rechaza con 400 si ya existe; el parche 0071 conserva el borrador y el cuerpo guardado hasta que la promocion aterriza, medido en el recorrido negativo_promocion_fallida_reintento) y para la promocion (idempotente, devuelve la misma decision). La pregunta y el comentario NO tienen clave de idempotencia: si el servidor confirma pero la respuesta se pierde, el reintento duplica (riesgo declarado).",
	"El autor de preguntas, respuestas y comentarios es el actor local almacenado (hodei-local-actor, «local» por defecto): la etiqueta «Anadir comentario como <actor>» lo declara antes de guardar.",
	"El borrador por Escape vive en la pestana (mapa en memoria, como el buffer de la ficha de HDB-314): recargar la pagina lo pierde.",
	"El veredicto numerico se lee junto a element_slices: cualquier exceso sobre el 1% queda descompuesto por elemento (grupos + resto reconciliado) y las excepciones acotan su causa medida. La revision independiente debe aceptar o rechazar cada excepcion.",
]


def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB319 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB319 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB319 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb319-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-319",
		"alcance": "R9-10 pestana Conversacion de la ficha Studio y cola Preguntas (preguntar, responder y promover a decision sobre los contratos Rust existentes)",
		"metodo": {
			"regions": "sheet crop x=[W-980,W) desktop, x=[0,W) mobile, y=[0,H) with the Conversacion tab active (conversacion/responder); feedback workspace x=[234,W) desktop, x=[0,W) mobile, y=[0,H) (rail R9-02 excluded)",
			"bands": "cabecera/titulo/pestanas/preguntas/nueva/comentarios/pie (sheet) and barra/titulo/tarjeta (feedback), cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is SHEET_LANDMARK_KEYS / FEEDBACK_LANDMARK_KEYS only: the meta_pill rect is measured in the element slices, not in edge_deltas, so the 0.0 edge claim does not cover the wider candidate pill",
			"flats": "median RGB patches within +/-5 per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel in Playwright; every write re-read on disk (task file sha256 + raw text, decision file, whole-backlog tree diff for the promotion), by CLI (task view --json / decision view --json field by field) and MCP (task_view over stdio); cancel negative proves the question stays open and unwritten; concurrent CLI answer while the panel is open meets the 409 conflict with the typed text preserved; direct API negatives prove the second answer is rejected and the repeated promotion returns the same decision with no duplicate file",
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
	conv_dump: dict[str, Any] = {}
	try:
		visual_rows, manifest = load_visual(kit_root)
		kit_check = verify_references(kit_root, manifest)
		manifest_doc = {
			"visual_rows": len(visual_rows),
			"unique_references": len(manifest),
			"r9_10_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-10"),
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
		for seed_key in (DETAIL_SEED_KEY, QUEUE_SEED_KEY):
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
				run1_cases = capture_cases(browser, server1, kit_root, proto, runs_dir, "run1", allocated)
				project_dir1 = copy1 / id_map["projects"]["HOD"]["dir"]
				conv_dump = conversacion_dump(server1, Path(binary), project_dir1, allocated)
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
		if not all(d["ok"] for d in determinism) or len(determinism) != 9:
			integrity_failures.append(f"run1/run2 determinism diverged: {determinism}")
		receipt["visual"]["determinism"] = determinism
		receipt["visual"]["element_slices_run1"] = {
			f'{case["state"]}-{case["width"]}': case.get("element_slices")
			for case in run1_cases
		}
		receipt["journeys"] = journeys
		receipt["conversacion_dump"] = conv_dump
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
		receipt["not_run"] = NOT_RUN
		receipt["risks"] = RISKS
		product_pass = bool(
			counts_ok
			and allocated.get(DETAIL_SEED_KEY)
			and allocated.get(QUEUE_SEED_KEY)
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run1_cases)
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2_cases)
			and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
			and not journey_failures
		)
		receipt["verdict"] = "PASS" if product_pass else "FAIL"
		receipt["verdict_detail"] = (
			"conversacion/responder/feedback regions within R9-10 tolerances and journeys pass"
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
		print(f"HDB319 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB319 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB319 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB319 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB319-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-319", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb319-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/conversacion-1440.png"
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

		with tempfile.TemporaryDirectory(prefix="hdb319-region-") as tmp:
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
			ok_same = region_compare319(ref_p, same_p, (0, 0, 400, 200), "conversacion")
			ok_shift = region_compare319(ref_p, shifted_p, (0, 0, 400, 200), "conversacion")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			empty_land = {"head": {"x": 20, "y": 20, "w": 40, "h": 20}, "title": None, "meta": None,
			              "tabs": None, "preguntas_titulo": None, "qcard": None, "q_texto": None,
			              "respuesta_label": None, "promocion": None, "sin_preguntas": None,
			              "nueva_label": None, "comentarios_titulo": None, "sin_comentarios": None,
			              "comentario_label": None, "foot": None}
			proto_land = dict(empty_land)
			cand_land = dict(empty_land)
			ok_sliced = region_compare319(ref_p, sliced_p, (0, 0, 400, 200), "conversacion", None, proto_land, cand_land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-head", groups.get("cabecera", {}).get("pixels_over") == 800, str(groups.get("cabecera", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB319-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB319-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB319-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB319-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB319-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB319-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB319-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-10 conversation + Preguntas queue harness and receipt (HDB-319).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB319_KIT", "/tmp/muse-r9-hdb319")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-319")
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








