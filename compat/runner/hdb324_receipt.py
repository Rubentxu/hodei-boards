"""R9-17 My work / agents harness and receipt (HDB-324).

Extends the R9 harness family (``hdb324_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the two delivered R9-17 surfaces —
Mi trabajo (mine: the Studio board over the shared actor pool)
and Agentes (agents: the coordination panel over the real claim
contracts) — over the workspace lab copy. Journeys change the
shared actor and watch the pool swap with the previous selection
emptied, claim HOD-105 from the panel and re-read holder and
lease by CLI, compete from a second browser context (Ane) whose
claim/renew/release attempts are refused 409/non-200 without
moving the lease, release and watch the unlock, claim HOD-106
(assigned to Ane) as Ilargia and watch it enter Mi trabajo with
its lock and leave on release, and add/accept evidence.

Exit-code contract (no false successes), mirroring HDB-324:

- ``0`` — harness integrity holds (references verify, seed/CLI
  agrees, both capture runs agree, journeys executed, negatives
  detected). The product verdict lives in the receipt;
  ``--strict-product`` also exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):
mine/agents — content crop ``x=[234,W)`` desktop / ``x=[0,W)``
mobile, ``y=[0,H)`` (rail R9-02 excluded).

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
import time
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

STATES = ["mine", "agents"]
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
RAIL_WIDTH = 234


def region_box(state: str, width: int, height: int) -> tuple[int, int, int, int]:
	"""Delivered region (x0, y0, x1, y1) for a state at a viewport size."""
	# Both R9-17 surfaces: the content area; the rail belongs to R9-02.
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
	if state == "agents":
		hero_bottom = _rect_bottom(landmarks.get("hero"), 260)
		why_top = _band_int(landmarks, "why_box", hero_bottom + 180)
		evidence_top = _band_int(landmarks, "evidence_box", why_top + 200)
		return [
			("cabecera", 0, hero_bottom),
			("selector", hero_bottom, why_top),
			("coordinacion", why_top, evidence_top),
			("evidencias_capsula", evidence_top, height),
		]
	tabs_bottom = _rect_bottom(landmarks.get("tab_board"), 160)
	lane_top = _band_int(landmarks, "lane_1", tabs_bottom + 120)
	return [
		("cabecera", 0, tabs_bottom),
		("resumen", tabs_bottom, lane_top),
		("tablero", lane_top, height),
	]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	if state == "agents":
		why = landmarks.get("why_box")
		if why:
			points["why_paper"] = (why["x"] + 6.0, why["y"] + 6.0)
		claim = landmarks.get("claim_btn")
		if claim:
			points["claim_main"] = (claim["x"] + 10.0, claim["y"] + claim["h"] / 2.0)
		pre = landmarks.get("capsule_pre")
		if pre:
			points["capsule_bg"] = (pre["x"] + 6.0, pre["y"] + 6.0)
	else:
		card = landmarks.get("card_1")
		if card:
			points["card1_paper"] = (card["x"] + 6.0, card["y"] + 6.0)
		tab = landmarks.get("tab_board")
		if tab:
			points["tab_active"] = (tab["x"] + 10.0, tab["y"] + tab["h"] / 2.0)
		filters_btn = landmarks.get("filters_btn")
		if filters_btn:
			points["filters_paper"] = (filters_btn["x"] + 6.0, filters_btn["y"] + 6.0)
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
	if state == "agents":
		groups = [
			("titulo", _one(proto, "title"), _one(cand, "title")),
			("pestana_coordinacion", _one(proto, "tab_coord"), _one(cand, "tab_coord")),
			("pestana_catalogo", _one(proto, "tab_catalog"), _one(cand, "tab_catalog")),
			("pestana_consola", _one(proto, "tab_console"), _one(cand, "tab_console")),
			("api_local", _one(proto, "api_btn"), _one(cand, "api_btn")),
			("ambito", _one(proto, "scope"), _one(cand, "scope")),
			("siguiente", _one(proto, "next_title"), _one(cand, "next_title")),
			("seleccionar_siguiente", _one(proto, "select_next_btn"), _one(cand, "select_next_btn")),
			("linea_heroe", _one(proto, "hero_line"), _one(cand, "hero_line")),
			("heroe", _one(proto, "hero"), _one(cand, "hero")),
			("selector_tarea", _one(proto, "task_select"), _one(cand, "task_select")),
			("detalle", _one(proto, "detail_btn"), _one(cand, "detail_btn")),
			("proponer", _one(proto, "propose_btn"), _one(cand, "propose_btn")),
			("por_que_titulo", _one(proto, "why_title"), _one(cand, "why_title")),
			("prioridad", _one(proto, "priority_pill"), _one(cand, "priority_pill")),
			("motivo", _one(proto, "reasons"), _one(cand, "reasons")),
			("reserva", _one(proto, "reservation"), _one(cand, "reservation")),
			("reservar", _one(proto, "claim_btn"), _one(cand, "claim_btn")),
			("por_que", _one(proto, "why_box"), _one(cand, "why_box")),
			("evidencias_titulo", _one(proto, "evidence_title"), _one(cand, "evidence_title")),
			("evidencias_vacio", _one(proto, "evidence_empty"), _one(cand, "evidence_empty")),
			("anadir_evidencia", _one(proto, "evidence_add"), _one(cand, "evidence_add")),
			("capsula_titulo", _one(proto, "capsule_title"), _one(cand, "capsule_title")),
			("json_capsula", _one(proto, "json_btn"), _one(cand, "json_btn")),
			("capsula_pre", _one(proto, "capsule_pre"), _one(cand, "capsule_pre")),
			("evidencias", _one(proto, "evidence_box"), _one(cand, "evidence_box")),
			("capsula", _one(proto, "capsule_box"), _one(cand, "capsule_box")),
		]
	else:
		groups = [
			("titulo", _one(proto, "title"), _one(cand, "title")),
			("pestana_activa", _one(proto, "tab_board"), _one(cand, "tab_board")),
			("listas_para_empezar", _one(proto, "ready_btn"), _one(cand, "ready_btn")),
			("filtros", _one(proto, "filters_btn"), _one(cand, "filters_btn")),
			("vistas", _one(proto, "views_btn"), _one(cand, "views_btn")),
			("resumen", _one(proto, "summary"), _one(cand, "summary")),
			("seleccionar_visibles", _one(proto, "select_visible_btn"), _one(cand, "select_visible_btn")),
			("tarjeta_1", _one(proto, "card_1"), _one(cand, "card_1")),
			("tarjeta_2", _one(proto, "card_2"), _one(cand, "card_2")),
			("tarjeta_3", _one(proto, "card_3"), _one(cand, "card_3")),
			("tarjeta_4", _one(proto, "card_4"), _one(cand, "card_4")),
			("tarjeta_5", _one(proto, "card_5"), _one(cand, "card_5")),
			("carril_1", _one(proto, "lane_1"), _one(cand, "lane_1")),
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


def region_compare324(reference: Path, candidate: Path, box: tuple[int, int, int, int],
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


# scope stays out of the agents edge keys: its text is the honest
# served wording ("Coordinación local") against the prototype's
# simulation label, a datum of the delivered profile rather than
# presentation; it is measured in the ambito slice instead. The
# topbar belongs to the shared Studio frame (R9-03), not to these
# pages.
MINE_EDGE_KEYS = (
	"title", "tab_board", "tab_list", "tab_flow", "ready_btn",
	"filters_btn", "views_btn", "summary", "select_visible_btn",
	"lane_1", "card_1", "card_2", "card_3", "card_4", "card_5",
)

AGENTS_EDGE_KEYS = (
	"title", "tab_coord", "tab_catalog", "tab_console", "api_btn",
	"hero", "hero_head", "next_title", "select_next_btn", "hero_line",
	"task_select", "detail_btn", "propose_btn", "why_box", "why_title",
	"reasons", "reservation", "claim_btn",
	"evidence_box", "evidence_title", "evidence_add", "evidence_empty",
	"capsule_box", "capsule_title", "json_btn", "capsule_pre",
)

def edge_compare324(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


PROTO_MINE_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const ws = document.querySelector('#workspace') || document.body;
  const main = document.querySelector('#mainContent') || ws;
  const byText = (root, t, sel='button') => root ? Array.from(root.querySelectorAll(sel)).find(e => (e.textContent || '').includes(t)) || null : null;
  const h1 = Array.from(ws.querySelectorAll('h1')).find(e => (e.textContent || '').includes('Mi trabajo')) || ws.querySelector('h1');
  const tabBtns = main ? Array.from(main.querySelectorAll('.tabs button')) : [];
  const summary = main ? (Array.from(main.querySelectorAll('small')).find(e => (e.textContent || '').includes('visibles')) || null) : null;
  const card = (taskId) => main ? main.querySelector(`.taskcard[data-task="${taskId}"]`) : null;
  return {
    topbar: rect(document.querySelector('#topbar')),
    title: rect(h1),
    tab_board: rect(tabBtns[0]),
    tab_list: rect(tabBtns[1]),
    tab_flow: rect(tabBtns[2]),
    ready_btn: rect(byText(main, 'Listas para empezar')),
    filters_btn: rect(byText(main, 'Filtros')),
    views_btn: rect(byText(main, 'Vistas')),
    summary: rect(summary),
    select_visible_btn: rect(byText(main, 'Seleccionar visibles')),
    lane_1: rect(main ? main.querySelector('.tri .lane .row') : null),
    card_1: rect(card('HOD-101')),
    card_2: rect(card('ND-101')),
    card_3: rect(card('HOD-105')),
    card_4: rect(card('HOD-108')),
    card_5: rect(card('ND-102')),
  };
}
"""

CAND_MINE_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const root = byId('studio-mine');
  const byText = (t) => root ? Array.from(root.querySelectorAll('button')).find(e => (e.textContent || '').includes(t)) || null : null;
  const cards = root ? Array.from(root.querySelectorAll('[data-testid="studio-task-card"]')) : [];
  const cardById = (id) => cards.find(e => Array.from(e.querySelectorAll('small')).some(s => (s.textContent || '').trim() === id)) || null;
  const laneHeads = root ? Array.from(root.querySelectorAll('.studio-board-lane-head')) : [];
  const summary = root ? (Array.from(root.querySelectorAll('small')).find(e => (e.textContent || '').includes('visibles')) || null) : null;
  return {
    topbar: rect(document.querySelector('[data-testid="studio-topbar"]')),
    title: rect(root ? root.querySelector('h1') : null),
    tab_board: rect(byId('studio-layout-board')),
    tab_list: rect(byId('studio-layout-list')),
    tab_flow: rect(byId('studio-layout-flow')),
    ready_btn: rect(byText('Listas para empezar')),
    filters_btn: rect(byId('task-filter-open')),
    views_btn: rect(byId('studio-views-open')),
    summary: rect(summary),
    select_visible_btn: rect(byText('Seleccionar visibles')),
    lane_1: rect(laneHeads[0]),
    card_1: rect(cardById('HOD-101')),
    card_2: rect(cardById('ND-101')),
    card_3: rect(cardById('HOD-105')),
    card_4: rect(cardById('HOD-108')),
    card_5: rect(cardById('ND-102')),
  };
}
"""

PROTO_AGENTS_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const ws = document.querySelector('#workspace') || document.body;
  const main = document.querySelector('#mainContent') || ws;
  const byText = (root, t, sel='button') => root ? Array.from(root.querySelectorAll(sel)).find(e => (e.textContent || '').includes(t)) || null : null;
  const h1 = Array.from(ws.querySelectorAll('h1')).find(e => (e.textContent || '').includes('Agentes')) || ws.querySelector('h1');
  const hero = main ? main.querySelector('.agHero') : null;
  const tabBtns = main ? Array.from(main.querySelectorAll('.tabs button')) : [];
  const scope = main ? (Array.from(main.querySelectorAll('span')).find(e => (e.textContent || '').includes('local ·')) || null) : null;
  const boxWith = (t) => main ? (Array.from(main.querySelectorAll('.box')).find(b => Array.from(b.querySelectorAll('strong')).some(s => (s.textContent || '').includes(t))) || null) : null;
  const whyBox = boxWith('Por qué esta tarea');
  const evidenceBox = boxWith('Evidencias');
  const capsuleBox = boxWith('Cápsula de contexto');
  const strongIn = (root, t) => root ? (Array.from(root.querySelectorAll('strong')).find(e => (e.textContent || '').includes(t)) || null) : null;
  return {
    topbar: rect(document.querySelector('#topbar')),
    title: rect(h1),
    scope: rect(scope),
    tab_coord: rect(tabBtns[0]),
    tab_catalog: rect(tabBtns[1]),
    tab_console: rect(tabBtns[2]),
    api_btn: rect(byText(main, 'API local')),
    hero: rect(hero),
    hero_head: rect(hero ? hero.querySelector('strong') : null),
    next_title: rect(main ? main.querySelector('.agTitle') : null),
    select_next_btn: rect(byText(hero, 'Seleccionar')),
    hero_line: rect(hero ? hero.querySelector('.muted') : null),
    task_select: rect(main ? main.querySelector('select.agSelect') : null),
    detail_btn: rect(byText(main, 'Detalle')),
    propose_btn: rect(byText(main, 'Proponer cambio')),
    why_box: rect(whyBox),
    why_title: rect(strongIn(whyBox, 'Por qué esta tarea')),
    priority_pill: rect(whyBox ? whyBox.querySelector('.pill') : null),
    reasons: rect(whyBox ? (whyBox.querySelector('.green') || whyBox.querySelector('.orange')) : null),
    reservation: rect(whyBox ? whyBox.querySelector('.agLine') : null),
    claim_btn: rect(byText(whyBox, 'Reservar 30 min')),
    evidence_box: rect(evidenceBox),
    evidence_title: rect(evidenceBox ? evidenceBox.querySelector('strong') : null),
    evidence_add: rect(byText(evidenceBox, 'Añadir')),
    evidence_empty: rect(evidenceBox ? evidenceBox.querySelector('.muted') : null),
    capsule_box: rect(capsuleBox),
    capsule_title: rect(capsuleBox ? capsuleBox.querySelector('strong') : null),
    json_btn: rect(byText(capsuleBox, 'JSON')),
    capsule_pre: rect(capsuleBox ? capsuleBox.querySelector('pre') : null),
  };
}
"""

CAND_AGENTS_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const root = byId('studio-agents');
  const hero = byId('studio-agents-hero');
  const why = byId('studio-agents-why');
  const evidence = byId('studio-agents-evidence');
  const capsule = byId('studio-agents-context');
  const findIn = (el, t) => el ? (Array.from(el.querySelectorAll('span')).find(e => (e.textContent || '').includes(t)) || null) : null;
  return {
    topbar: rect(document.querySelector('[data-testid="studio-topbar"]')),
    title: rect(root ? root.querySelector('h1') : null),
    scope: rect(byId('studio-agents-scope')),
    tab_coord: rect(byId('studio-agents-tab-coordination')),
    tab_catalog: rect(byId('studio-agents-tab-catalog')),
    tab_console: rect(byId('studio-agents-tab-console')),
    api_btn: rect(byId('studio-agents-api')),
    hero: rect(hero),
    hero_head: rect(hero ? hero.querySelector('.studio-agents-hero-head') : null),
    next_title: rect(byId('studio-agents-next-title')),
    select_next_btn: rect(byId('studio-agents-select-next')),
    hero_line: rect(findIn(hero, 'Primero se descartan')),
    task_select: rect(byId('studio-agents-task-select')),
    detail_btn: rect(byId('studio-agents-detail')),
    propose_btn: rect(byId('studio-agents-propose')),
    why_box: rect(why),
    why_title: rect(why ? Array.from(why.querySelectorAll('strong')).find(e => (e.textContent || '').includes('Por qué esta tarea')) : null),
    priority_pill: rect(byId('studio-agents-priority')),
    reasons: rect(byId('studio-agents-reasons')),
    reservation: rect(byId('studio-agents-reservation')),
    claim_btn: rect(byId('studio-agents-claim')),
    evidence_box: rect(evidence),
    evidence_title: rect(evidence ? evidence.querySelector('strong') : null),
    evidence_add: rect(byId('studio-agents-evidence-add')),
    evidence_empty: rect(findIn(evidence, 'Añadir pruebas')),
    capsule_box: rect(capsule),
    capsule_title: rect(capsule ? capsule.querySelector('strong') : null),
    json_btn: rect(byId('studio-agents-context-download')),
    capsule_pre: rect(byId('studio-agents-context-pre')),
  };
}
"""

def _proto_open_mine(page) -> None:
	"""Open the prototype Mi trabajo view through its own rail."""
	if page.viewport_size["width"] <= 390:
		page.locator("#topbar button").first.click()
	page.locator("#rail button", has_text="Mi trabajo").first.click()
	try:
		page.wait_for_selector(".taskcard", timeout=20000)
		page.wait_for_function(
			"() => (document.querySelector('#mainContent') || document.body).textContent.includes('5 visibles')",
			timeout=20000,
		)
	except Exception as error:
		raise PrototypeRender(
			f"prototype mine view did not render: {_short(page.content(), 300)}"
		) from error


def _proto_open_agents(page) -> None:
	"""Open the prototype Agentes view through its own rail."""
	if page.viewport_size["width"] <= 390:
		page.locator("#topbar button").first.click()
	page.locator("#rail button", has_text="Agentes").first.click()
	try:
		page.wait_for_selector(".agHero", timeout=20000)
		page.wait_for_selector("select.agSelect", timeout=20000)
	except Exception as error:
		raise PrototypeRender(
			f"prototype agents view did not render: {_short(page.content(), 300)}"
		) from error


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
		"mine": (_proto_open_mine, PROTO_MINE_LANDMARKS_JS),
		"agents": (_proto_open_agents, PROTO_AGENTS_LANDMARKS_JS),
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
		cmp_result = region_compare324(reference, shot, box, state)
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
	if state == "agents":
		interactive = {"tab_coord", "tab_catalog", "tab_console", "api_btn", "select_next_btn", "task_select", "detail_btn", "propose_btn", "claim_btn", "evidence_add", "json_btn"}
	else:
		interactive = {"tab_board", "tab_list", "tab_flow", "ready_btn", "filters_btn", "views_btn", "select_visible_btn", "card_1", "card_2", "card_3", "card_4", "card_5"}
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
	"""Capture the six Visual.csv R9-17 cases (mine/agents x 3 sizes)."""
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
			if state == "mine":
				page.goto(server.address + "/projects/hod/my-work")
				page.wait_for_selector('[data-testid="studio-mine"]', timeout=30000)
				page.wait_for_function(
					"() => (document.querySelector('[data-testid=\"studio-mine\"]')?.textContent || '').includes('ND-102')",
					timeout=30000,
				)
			else:
				page.goto(server.address + "/projects/hod/agents")
				page.wait_for_selector('[data-testid="studio-agents-task-select"]', timeout=30000)
				page.wait_for_function(
					"() => { const r = document.querySelector('[data-testid=\"studio-agents-reservation\"]');"
					" const t = document.querySelector('[data-testid=\"studio-agents-next-title\"]');"
					" return Boolean(r && r.textContent.includes('Libre') && t && t.textContent.includes('HOD-101')); }",
					timeout=30000,
				)
			page.wait_for_timeout(1000)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			landmarks_js = CAND_AGENTS_LANDMARKS_JS if state == "agents" else CAND_MINE_LANDMARKS_JS
			cand_landmarks = page.evaluate(landmarks_js)
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(state, proto_landmarks, height)
			reference = _reference_path(kit_root, state, width)
			box = region_box(state, width, height)
			pixels = region_compare324(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
			edge_keys = AGENTS_EDGE_KEYS if state == "agents" else MINE_EDGE_KEYS
			edges = edge_compare324(proto_landmarks, cand_landmarks, width, edge_keys)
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


# No seed adjustment for R9-17: the shared seed builder already
# carries the claim this screen needs (HOD-104 held by Ada, serving
# as the competing-holder datum outside the pristine targets) and
# HOD-105 free for the next-work hero. Journeys claim, compete,
# expire and release through the real UI and API afterwards.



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
	if path.startswith("/api/"):
		path = "/projects/hod" + path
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


def _api_status_json(server: WsServer, method: str, path: str, body: dict[str, Any] | None = None) -> tuple[int, dict[str, Any]]:
	"""(status, json) pair over _api_call, with the HOD project prefix."""
	if path.startswith("/api/"):
		path = "/projects/hod" + path
	resp = _api_call(server, method, path, body)
	return resp["http_status"], (resp.get("json") or {})


def _tasks_api(server: WsServer) -> list[dict[str, Any]]:
	return _api_json(server, "/projects/hod/api/tasks")


def _task_api(server: WsServer, task_id: str) -> dict[str, Any]:
	found = next((t for t in _tasks_api(server) if t.get("id") == task_id), None)
	assert found is not None, f"task {task_id} missing from API list"
	return found


def _cli_explain(binary: Path, project_dir: Path, task_id: str, actor: str) -> dict[str, Any]:
	"""Read holder/state/lease back through the CLI (`task explain`)."""
	proc = subprocess.run(
		[str(binary), "task", "explain", task_id, "--actor", actor, "--json"],
		cwd=str(project_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=120,
	)
	assert proc.returncode == 0, f"task explain {task_id} failed: {_short(proc.stderr, 400)}"
	return json.loads(proc.stdout)


def _locked_snapshot(project_dir: Path) -> dict[str, str]:
	"""Hashes of the claim journal files (outside the task snapshot)."""
	out: dict[str, str] = {}
	for root_name in ("backlog/.locks", ".git/backlog.md/locks/claims"):
		base = project_dir / root_name
		if not base.is_dir():
			continue
		for path in sorted(base.rglob("*")):
			if path.is_file():
				out[root_name + "/" + path.relative_to(base).as_posix()] = hashlib.sha256(path.read_bytes()).hexdigest()
	return out


def _evidence_snapshot(project_dir: Path) -> dict[str, str]:
	"""Hashes of the evidence store files (outside the task snapshot)."""
	out: dict[str, str] = {}
	base = project_dir / "backlog" / ".evidence"
	if base.is_dir():
		for path in sorted(base.rglob("*")):
			if path.is_file():
				out["backlog/.evidence/" + path.relative_to(base).as_posix()] = hashlib.sha256(path.read_bytes()).hexdigest()
	return out


def coordination_dump(server: WsServer, binary: Path, master: Path, id_map: dict[str, Any]) -> dict[str, Any]:
	"""Pristine coordination state: the served next selection, the
	target eligibility, the my-work pool and the same eligibility
re-read through the CLI."""
	hod_dir = master / id_map["projects"]["HOD"]["dir"]
	next_ilargia = _api_json(server, "/api/work/next?actor=Ilargia")
	next_ane = _api_json(server, "/api/work/next?actor=Ane")
	eligibility = _api_json(server, "/api/tasks/HOD-105/eligibility?actor=Ilargia")
	my_work = _api_json(server, "/api/work/my-work?actor=Ilargia")
	cli = _cli_explain(binary, hod_dir, "HOD-105", "Ilargia")

	def brief(selection: dict[str, Any]) -> dict[str, Any]:
		return {
			"outcome": selection.get("outcome"),
			"reserved": selection.get("reserved"),
			"selected": (selection.get("selected") or {}).get("taskId"),
			"rankedEligible": [entry.get("taskId") for entry in selection.get("rankedEligible") or []],
		}

	def claims_view(doc: dict[str, Any]) -> dict[str, Any]:
		return {
			key: doc.get(key)
			for key in ("claimState", "claimHolderSubject", "claimGeneration", "leaseExpiresAtUnix", "eligible", "reasons", "isReady")
			if key in doc
		}

	return {
		"next_ilargia": brief(next_ilargia),
		"next_ane": brief(next_ane),
		"eligibility_hod105_ilargia": claims_view(eligibility),
		"my_work_hod_ilargia_ids": [item.get("taskId") for item in my_work.get("items") or []],
		"cli_explain_hod105_ilargia": claims_view(cli),
	}


def run_journeys(browser: Any, server: WsServer, binary: Path, workspace_copy: Path,
				 id_map: dict[str, Any]) -> dict[str, Any]:
	"""Real R9-17 journeys: actor pool, coordination panel, claim
	competition, release and evidence over the served contracts."""
	results: dict[str, Any] = {}
	hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]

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
			results[name] = {"result": "FAIL", "detail": {"error": f"{type(exc).__name__}: {str(exc)[:600]}"}}
		finally:
			for testid, action in (
				("studio-task-panel", "escape"),
				("studio-agents-release-confirm-dialog", "studio-agents-release-confirm-cancel"),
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

	def goto_mine() -> None:
		page.goto(server.address + "/projects/hod/my-work")
		page.wait_for_selector('[data-testid="studio-mine"]', timeout=30000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-mine\"]')?.textContent || '').includes('ND-102')",
			timeout=30000,
		)
		page.wait_for_timeout(900)

	def goto_agents(task_id: str | None = None) -> None:
		page.goto(server.address + "/projects/hod/agents")
		page.wait_for_selector('[data-testid="studio-agents-task-select"]', timeout=30000)
		if task_id:
			page.locator('[data-testid="studio-agents-task-select"]').select_option(value=task_id)
		page.wait_for_function(
			"() => { const r = document.querySelector('[data-testid=\"studio-agents-reservation\"]');"
			" return Boolean(r && r.textContent.trim() && !r.textContent.includes('…')); }",
			timeout=30000,
		)
		page.wait_for_timeout(900)

	def mine_ids() -> list[Any]:
		return page.evaluate(
			"() => Array.from(document.querySelectorAll('[data-testid=\"studio-mine\"] [data-testid=\"studio-task-card\"]'))"
			".map(e => Array.from(e.querySelectorAll('small')).map(s => s.textContent.trim())"
			".find(t => /^(HOD|ND|PK)-/.test(t)) || null)"
		)

	def summary_text() -> str:
		return page.evaluate(
			"() => (Array.from(document.querySelectorAll('[data-testid=\"studio-mine\"] small'))"
			".find(e => e.textContent.includes('visibles')) || {}).textContent?.trim() || ''"
		)

	def reservation_text() -> str:
		return page.locator('[data-testid="studio-agents-reservation"]').inner_text().strip()

	def journey_lista_mine() -> dict[str, Any]:
		goto_mine()
		ids = mine_ids()
		summary = summary_text()
		title = page.locator('[data-testid="studio-mine"] h1').inner_text().strip()
		locks = page.locator('[data-testid="studio-mine"] [data-testid="studio-claim-lock"]').count()
		api_items = [item.get("taskId") for item in _api_json(server, "/api/work/my-work?actor=Ilargia").get("items") or []]
		assert title == "Mi trabajo", title
		assert ids == ["HOD-101", "ND-101", "HOD-105", "HOD-108", "ND-102"], ids
		assert summary == "5 visibles · 2 completadas", summary
		assert locks == 0, locks
		assert api_items == ["HOD-101", "HOD-105", "HOD-108"], api_items
		return {"title": title, "card_ids": ids, "summary": summary, "claim_locks": locks,
				"api_my_work_hod_ids": api_items}

	def journey_cambiar_actor() -> dict[str, Any]:
		goto_mine()
		page.locator('[data-testid="studio-mine"] button', has_text="Seleccionar visibles").click(timeout=10000)
		page.wait_for_function(
			"() => document.body.innerText.includes('Acciones · 5')", timeout=10000,
		)
		selected_before = True
		# Goldfish correction (4): with the detail panel open, changing
		# actor must also close/empty the previous actor's panel, not
		# only the batch selection. The modal backdrop covers the rail
		# select, so the switch goes through the same persist+event the
		# rail handler performs (localStorage + LOCAL_ACTOR_CHANGED_EVENT);
		# select_option is attempted first and the path actually used
		# is recorded in the detail.
		page.locator('[data-testid="studio-task-card"]').first.click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
		panel_open_before = page.locator('[data-testid="studio-task-panel"]').count() > 0
		panel_title_before = page.locator('[data-testid="studio-task-title"]').input_value()
		actor_switch_via = "rail-select"
		try:
			page.locator('[data-testid="studio-actor-select"]').select_option(label="Ane", timeout=8000)
		except Exception:
			actor_switch_via = "persist-event"
			page.evaluate(
				"() => { localStorage.setItem('hodei-local-actor', 'Ane'); "
				"window.dispatchEvent(new CustomEvent('hodei-local-actor-changed', {detail: 'Ane'})); }"
			)
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=15000)
		panel_closed_after = page.locator('[data-testid="studio-task-panel"]').count() == 0
		page.wait_for_function(
			"() => document.body.innerText.includes('3 visibles')", timeout=30000,
		)
		page.wait_for_timeout(700)
		ids_ane = mine_ids()
		actions_after = "Acciones ·" in page.evaluate("() => document.body.innerText")
		page.locator('[data-testid="studio-actor-select"]').select_option(label="Ilargia")
		page.wait_for_function(
			"() => document.body.innerText.includes('5 visibles')", timeout=30000,
		)
		page.wait_for_timeout(700)
		ids_back = mine_ids()
		assert selected_before, "selection was not made before the switch"
		assert panel_open_before, "detail panel did not open before the switch"
		assert panel_closed_after, "previous actor detail panel survived the switch"
		assert ids_ane == ["HOD-102", "HOD-106", "HOD-109"], ids_ane
		assert not actions_after, "previous actor selection survived the switch"
		assert ids_back == ["HOD-101", "ND-101", "HOD-105", "HOD-108", "ND-102"], ids_back
		return {"selection_before_switch": selected_before, "ane_card_ids": ids_ane,
				"actions_after_switch": actions_after, "ilargia_card_ids_restored": ids_back,
				"panel_open_before_switch": panel_open_before, "panel_title_before_switch": panel_title_before,
				"panel_closed_after_switch": panel_closed_after, "actor_switch_via": actor_switch_via}

	def journey_arrastre_cruzado() -> dict[str, Any]:
		# Goldfish correction (5): a real cross-project drag in mine.
		# ND-101 belongs to NextDraw; dropping its card into another
		# lane goes through the active project's (HOD) reorder/move
		# client. It must not be credited as success: the board shows
		# its error alert and the whole workspace tree (owner file
		# included) stays byte-identical.
		goto_mine()
		tree_before = _tree_snapshot_workspace(workspace_copy)
		ids_before = mine_ids()
		drag = page.evaluate("""() => {
			const cards = Array.from(document.querySelectorAll('[data-testid="studio-mine"] [data-testid="studio-task-card"]'));
			const card = cards.find(c => Array.from(c.querySelectorAll('small')).some(s => s.textContent.trim() === 'ND-101'));
			if (!card) return {error: 'ND-101 card not found'};
			const lanes = Array.from(document.querySelectorAll('[data-testid="studio-mine"] .studio-board-lane'));
			const sourceLane = card.closest('.studio-board-lane');
			const targetLane = lanes.find(l => l !== sourceLane);
			if (!sourceLane || !targetLane) return {error: 'lane not found'};
			const dt = new DataTransfer();
			card.dispatchEvent(new DragEvent('dragstart', {bubbles: true, cancelable: true, dataTransfer: dt}));
			targetLane.dispatchEvent(new DragEvent('dragenter', {bubbles: true, cancelable: true, dataTransfer: dt}));
			targetLane.dispatchEvent(new DragEvent('dragover', {bubbles: true, cancelable: true, dataTransfer: dt}));
			targetLane.dispatchEvent(new DragEvent('drop', {bubbles: true, cancelable: true, dataTransfer: dt}));
			card.dispatchEvent(new DragEvent('dragend', {bubbles: true, cancelable: true, dataTransfer: dt}));
			return {droppedTaskId: dt.getData('text/plain'), sourceStatus: dt.getData('text/status'),
				targetLaneTitle: (targetLane.querySelector('.studio-board-lane-head span[id]')?.textContent || '').trim()};
		}""")
		assert drag.get("droppedTaskId") == "ND-101", drag
		assert drag.get("sourceStatus") and drag.get("targetLaneTitle") and drag.get("sourceStatus") != drag.get("targetLaneTitle"), drag
		page.wait_for_selector('.studio-board-error', timeout=15000)
		error_text = page.locator('.studio-board-error').first.inner_text().strip()
		page.wait_for_timeout(700)
		tree_changed = _changed_keys(tree_before, _tree_snapshot_workspace(workspace_copy))
		ids_after = mine_ids()
		assert error_text and ("ND-101" in error_text or "reorder" in error_text.lower()), error_text
		assert tree_changed == [], f"cross-project drag wrote files: {tree_changed}"
		assert ids_after == ids_before, (ids_before, ids_after)
		return {"dragged_task": drag["droppedTaskId"], "source_status": drag["sourceStatus"],
				"target_lane": drag["targetLaneTitle"], "board_error": error_text,
				"workspace_tree_changed": tree_changed, "pool_unchanged": ids_after == ids_before}

	def journey_panel() -> dict[str, Any]:
		goto_agents()
		hero = page.locator('[data-testid="studio-agents-next-title"]').inner_text().strip()
		selector_value = page.locator('[data-testid="studio-agents-task-select"]').input_value()
		reasons = page.locator('[data-testid="studio-agents-reasons"]').inner_text().strip()
		reservation = reservation_text()
		priority = page.locator('[data-testid="studio-agents-priority"]').inner_text().strip()
		evidence_title = page.locator('[data-testid="studio-agents-evidence"] strong').first.inner_text().strip()
		capsule = page.locator('[data-testid="studio-agents-context-pre"]').inner_text()
		page.locator('[data-testid="studio-agents-api"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-agents-api-panel"]', timeout=10000)
		api_panel = page.locator('[data-testid="studio-agents-api-panel"]').inner_text()
		page.locator('[data-testid="studio-agents-api"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-agents-api-panel"]', state="detached", timeout=10000)
		page.locator('[data-testid="studio-agents-tab-catalog"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-agents-notice"]', timeout=10000)
		notice = page.locator('[data-testid="studio-agents-notice"]').inner_text()
		page.locator('[data-testid="studio-agents-notice-dismiss"]').click(timeout=10000)
		assert hero == "HOD-101 · Validar el destino de cada propuesta", hero
		assert selector_value == "HOD-101", selector_value
		assert reasons == "Sin impedimentos bloqueantes", reasons
		assert reservation == "Reserva · Libre", reservation
		assert priority == "Alta", priority
		assert evidence_title == "Evidencias · 0", evidence_title
		assert '"ref": "HOD-101"' in capsule and '"titulo": "Validar el destino de cada propuesta"' in capsule, capsule[:200]
		assert "API local servida por Rust" in api_panel, api_panel[:200]
		assert "R9-18" in notice and "entradas servidas" in notice, notice
		return {"hero": hero, "selector": selector_value, "reasons": reasons, "reservation": reservation,
				"priority": priority, "evidence_title": evidence_title, "capsule_ref_line": '"ref": "HOD-101"' in capsule,
				"api_panel": api_panel[:160], "catalog_notice": notice[:200]}

	def journey_competencia() -> dict[str, Any]:
		claims_before = _locked_snapshot(hod_dir)
		tree_before = _tree_snapshot_workspace(workspace_copy)
		goto_agents("HOD-105")
		page.locator('[data-testid="studio-agents-claim"]').click(timeout=10000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-agents-notice\"]')?.textContent || '')"
			".includes('Reserva de HOD-105 creada para Ilargia')",
			timeout=20000,
		)
		reservation_after = reservation_text()
		cli = _cli_explain(binary, hod_dir, "HOD-105", "Ilargia")
		api_elig = _api_json(server, "/api/tasks/HOD-105/eligibility?actor=Ilargia")
		tree_changed = _changed_keys(tree_before, _tree_snapshot_workspace(workspace_copy))
		claims_changed = _changed_keys(claims_before, _locked_snapshot(hod_dir))
		assert "Ilargia" in reservation_after and "quedan" in reservation_after, reservation_after
		assert cli.get("claimHolderSubject") == "Ilargia" and cli.get("claimState") == "held-by-you", cli
		assert api_elig.get("leaseExpiresAtUnix") == cli.get("leaseExpiresAtUnix"), (api_elig, cli)
		assert tree_changed == [], f"task files changed by a claim: {tree_changed}"
		assert claims_changed and all(".locks" in key or "locks/claims" in key for key in claims_changed), claims_changed

		loser_context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
											timezone_id="Europe/Madrid", color_scheme="light")
		loser_context.add_init_script(
			"try { localStorage.setItem('hodei.studioNavigation', 'on'); "
			"localStorage.setItem('hodei-local-actor', 'Ane'); } catch (e) {}"
		)
		loser = loser_context.new_page()
		try:
			loser.goto(server.address + "/projects/hod/agents")
			loser.wait_for_selector('[data-testid="studio-agents-task-select"]', timeout=30000)
			loser.locator('[data-testid="studio-agents-task-select"]').select_option(value="HOD-105")
			loser.wait_for_function(
				"() => (document.querySelector('[data-testid=\"studio-agents-reservation\"]')?.textContent || '').includes('Ilargia')",
				timeout=30000,
			)
			loser.wait_for_timeout(700)
			loser_ui = {
				"reservation": loser.locator('[data-testid="studio-agents-reservation"]').inner_text().strip(),
				"reasons": loser.locator('[data-testid="studio-agents-reasons"]').inner_text().strip(),
				"holder_only_visible": loser.locator('[data-testid="studio-agents-holder-only"]').count() > 0,
				"claim_button_count": loser.locator('[data-testid="studio-agents-claim"]').count(),
			}
			attempts = loser.evaluate(
				"""async () => {
				  const post = async (path, body) => {
				    const r = await fetch('/projects/hod/api' + path, {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify(body)});
				    return {status: r.status, text: (await r.text()).slice(0, 240)};
				  };
				  const er = await fetch('/projects/hod/api/tasks/HOD-105/eligibility?actor=Ane');
				  const elig = await er.json();
				  const claim = await post('/tasks/HOD-105/claim', {actor: 'Ane', leaseTtlSeconds: 1800});
				  const renew = await post('/tasks/HOD-105/renew', {actor: 'Ane', generation: elig.claimGeneration, leaseTtlSeconds: 1800});
				  const release = await post('/tasks/HOD-105/release', {actor: 'Ane', generation: elig.claimGeneration});
				  return {generation: elig.claimGeneration, claim, renew, release};
				}"""
			)
		finally:
			loser_context.close()
		cli_after = _cli_explain(binary, hod_dir, "HOD-105", "Ilargia")
		assert loser_ui["claim_button_count"] == 0 and loser_ui["holder_only_visible"], loser_ui
		assert attempts["claim"]["status"] == 409, attempts
		assert attempts["renew"]["status"] in (400, 409) and attempts["release"]["status"] in (400, 409), attempts
		assert cli_after.get("claimHolderSubject") == "Ilargia", cli_after
		assert cli_after.get("leaseExpiresAtUnix") == cli.get("leaseExpiresAtUnix"), (cli, cli_after)
		reservation_winner = reservation_text()
		assert "Ilargia" in reservation_winner, reservation_winner
		return {
			"winner_reservation": reservation_after, "cli_holder": cli.get("claimHolderSubject"),
			"cli_generation": cli.get("claimGeneration"), "cli_lease": cli.get("leaseExpiresAtUnix"),
			"tree_changed_by_claim": tree_changed, "journal_changed_by_claim": claims_changed,
			"loser_ui": loser_ui, "loser_attempts": attempts,
			"holder_after_attempts": cli_after.get("claimHolderSubject"), "lease_unchanged": True,
		}

	def journey_liberar() -> dict[str, Any]:
		goto_agents("HOD-105")
		assert "Ilargia" in reservation_text(), reservation_text()
		page.locator('[data-testid="studio-agents-release"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-agents-release-confirm-dialog"]', timeout=10000)
		page.locator('[data-testid="studio-agents-release-confirm-confirm"]').click(timeout=10000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-agents-notice\"]')?.textContent || '').includes('liberada')",
			timeout=20000,
		)
		page.wait_for_timeout(600)
		reservation = reservation_text()
		cli = _cli_explain(binary, hod_dir, "HOD-105", "Ilargia")
		claim_back = page.locator('[data-testid="studio-agents-claim"]').count()
		assert reservation == "Reserva · Libre", reservation
		assert cli.get("claimState") in ("free", "released"), cli
		assert claim_back == 1, claim_back
		return {"reservation_after_release": reservation, "cli_claim_state": cli.get("claimState"),
				"claim_button_back": claim_back}

	def journey_claim_pool() -> dict[str, Any]:
		goto_agents("HOD-106")
		assert reservation_text() == "Reserva · Libre", reservation_text()
		page.locator('[data-testid="studio-agents-claim"]').click(timeout=10000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-agents-notice\"]')?.textContent || '')"
			".includes('Reserva de HOD-106 creada para Ilargia')",
			timeout=20000,
		)
		cli = _cli_explain(binary, hod_dir, "HOD-106", "Ilargia")
		assert cli.get("claimHolderSubject") == "Ilargia" and cli.get("claimState") == "held-by-you", cli
		goto_mine()
		ids_with = mine_ids()
		lock_in_card = page.locator('[data-testid="studio-task-card"]', has_text="HOD-106").locator(
			'[data-testid="studio-claim-lock"]').count()
		goto_agents("HOD-106")
		page.locator('[data-testid="studio-agents-release"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-agents-release-confirm-dialog"]', timeout=10000)
		page.locator('[data-testid="studio-agents-release-confirm-confirm"]').click(timeout=10000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-agents-notice\"]')?.textContent || '').includes('liberada')",
			timeout=20000,
		)
		goto_mine()
		ids_without = mine_ids()
		cli_after = _cli_explain(binary, hod_dir, "HOD-106", "Ilargia")
		assert "HOD-106" in ids_with and lock_in_card >= 1, (ids_with, lock_in_card)
		assert "HOD-106" not in ids_without, ids_without
		assert cli_after.get("claimState") in ("free", "released"), cli_after
		return {"cli_holder_while_claimed": cli.get("claimHolderSubject"), "mine_ids_with_claim": ids_with,
				"claim_lock_in_hod106_card": lock_in_card, "mine_ids_after_release": ids_without,
				"cli_state_after_release": cli_after.get("claimState")}

	def journey_evidencia() -> dict[str, Any]:
		goto_agents("HOD-105")
		evidence_before = _evidence_snapshot(hod_dir)
		tree_before = _tree_snapshot_workspace(workspace_copy)
		page.locator('[data-testid="studio-agents-evidence-add"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-agents-evidence-form"]', timeout=10000)
		page.locator('[data-testid="studio-agents-evidence-method"]').fill("Prueba de navegador HDB-324")
		page.locator('[data-testid="studio-agents-evidence-save"]').click(timeout=10000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-agents-notice\"]')?.textContent || '')"
			".includes('Evidencia registrada')",
			timeout=20000,
		)
		page.wait_for_selector('[data-testid="studio-agents-evidence-item"]', timeout=10000)
		item_before = page.locator('[data-testid="studio-agents-evidence-item"]').first.inner_text()
		page.locator('[data-testid="studio-agents-evidence-accept"]').first.click(timeout=10000)
		page.wait_for_function(
			"() => (document.querySelector('[data-testid=\"studio-agents-notice\"]')?.textContent || '')"
			".includes('Criterio aceptado')",
			timeout=20000,
		)
		page.wait_for_timeout(600)
		item_after = page.locator('[data-testid="studio-agents-evidence-item"]').first.inner_text()
		report = _api_json(server, "/api/tasks/HOD-105/evidence")
		supports = [s for group in report.get("criteria") or [] for s in group.get("supports") or []]
		accepted = any(((s.get("record") or {}).get("acceptor") or {}).get("subject") for s in supports) or any(
			group.get("acceptances") for group in report.get("criteria") or []
		)
		changed = _changed_keys(evidence_before, _evidence_snapshot(hod_dir))
		tree_changed = _changed_keys(tree_before, _tree_snapshot_workspace(workspace_copy))
		assert "Pendiente" in item_before, item_before
		assert "Aceptada" in item_after, item_after
		assert accepted, report
		assert changed, "evidence store did not change"
		assert tree_changed == [], f"evidence write leaked into task files: {tree_changed}"
		return {"item_before_accept": item_before.replace("\n", " ")[:200],
				"item_after_accept": item_after.replace("\n", " ")[:200], "api_accepted": accepted,
				"evidence_changed_files": changed, "tree_changed": tree_changed}

	def journey_detalle() -> dict[str, Any]:
		goto_agents("HOD-105")
		page.locator('[data-testid="studio-agents-detail"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
		title = page.locator('[data-testid="studio-task-panel"] [data-testid="studio-task-title"]').input_value()
		page.locator('[data-testid="studio-task-panel"] [data-testid="studio-task-proposal"]').click(timeout=10000)
		page.wait_for_function(
			"() => document.querySelector('[data-testid=\"studio-task-panel\"]')?.textContent?.includes('R9-20')",
			timeout=10000,
		)
		proposal_text = page.locator('[data-testid="studio-task-panel"]').inner_text()
		page.keyboard.press("Escape")
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=10000)
		assert title == "Recuperar el borrador al volver", title
		assert "R9-20" in proposal_text, proposal_text[:200]
		return {"panel_title": title, "proposal_declared_r9_20": "R9-20" in proposal_text}

	def journey_movil() -> dict[str, Any]:
		mctx = browser.new_context(viewport={"width": 390, "height": 844}, locale="en-US",
								   timezone_id="Europe/Madrid", color_scheme="light")
		mctx.add_init_script(
			"try { localStorage.setItem('hodei.studioNavigation', 'on'); "
			"localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
		)
		mpage = mctx.new_page()
		try:
			mpage.goto(server.address + "/projects/hod/my-work")
			mpage.wait_for_selector('[data-testid="studio-mine"]', timeout=30000)
			mpage.wait_for_function(
				"() => (document.querySelector('[data-testid=\"studio-mine\"]')?.textContent || '').includes('ND-102')",
				timeout=30000,
			)
			mine_overflow = mpage.evaluate("() => document.documentElement.scrollWidth <= window.innerWidth + 1")
			mpage.goto(server.address + "/projects/hod/agents")
			mpage.wait_for_selector('[data-testid="studio-agents-claim"]', timeout=30000)
			mpage.wait_for_function(
				"() => (document.querySelector('[data-testid=\"studio-agents-reservation\"]')?.textContent || '').includes('Libre')",
				timeout=30000,
			)
			claim_box = mpage.locator('[data-testid="studio-agents-claim"]').bounding_box()
			agents_overflow = mpage.evaluate("() => document.documentElement.scrollWidth <= window.innerWidth + 1")
			assert mine_overflow and agents_overflow, (mine_overflow, agents_overflow)
			assert claim_box and claim_box["x"] >= 0 and claim_box["x"] + claim_box["width"] <= 390, claim_box
			return {"mine_no_horizontal_overflow": mine_overflow, "agents_no_horizontal_overflow": agents_overflow,
					"claim_button_box": claim_box}
		finally:
			mctx.close()

	def journey_clasico() -> dict[str, Any]:
		goto_mine()
		page.evaluate(
			"localStorage.setItem('hodei.studioNavigation', 'false');"
			" window.dispatchEvent(new CustomEvent('hodei-studio-navigation-changed', {detail: false}))"
		)
		page.wait_for_selector('[data-testid="my-work-page"]', timeout=20000)
		actor_input = page.locator('[data-testid="my-work-actor"]').count()
		summary = page.evaluate("() => document.body.innerText.includes('assigned to you or claimed by you')")
		page.evaluate(
			"localStorage.setItem('hodei.studioNavigation', 'on');"
			" window.dispatchEvent(new CustomEvent('hodei-studio-navigation-changed', {detail: true}))"
		)
		page.wait_for_selector('[data-testid="studio-mine"]', timeout=20000)
		assert actor_input > 0, "classic MyWorkPage actor control missing"
		return {"classic_my_work_page": True, "classic_actor_control_count": actor_input,
				"classic_pool_rule_text": bool(summary)}

	record("lista_mine", journey_lista_mine)
	record("cambiar_actor_vacia_contexto", journey_cambiar_actor)
	record("arrastre_cruzado_mine", journey_arrastre_cruzado)
	record("panel_coordinacion", journey_panel)
	record("competencia_dos_clientes", journey_competencia)
	record("liberar_y_desbloqueo", journey_liberar)
	record("claim_entra_en_mi_trabajo", journey_claim_pool)
	record("evidencia_registrar_y_aceptar", journey_evidencia)
	record("detalle_y_proponer_desde_agentes", journey_detalle)
	record("movil_mine_agents", journey_movil)
	record("clasico_mi_trabajo", journey_clasico)
	context.close()
	results["_page_errors"] = page_errors
	return results


def api_negatives(server: WsServer, binary: Path, workspace_copy: Path, id_map: dict[str, Any]) -> dict[str, Any]:
	"""API negatives over HOD-103: preview reserves nothing, the
	loser's claim/renew/release are refused without moving the
	lease, a wrong-generation renew moves nothing, and an expired
	lease cannot be renewed by its old holder. Server state only;
	the disk tree is not asserted here."""
	task_id = "HOD-103"
	out: dict[str, Any] = {}

	status, body = _api_status_json(server, "GET", "/api/work/next")
	out["next_without_actor_status"] = status
	assert status == 400, out

	status, preview = _api_status_json(server, "GET", "/api/work/next?actor=Ilargia")
	out["preview"] = {
		"status": status, "outcome": preview.get("outcome"), "reserved": preview.get("reserved"),
		"selected": (preview.get("selected") or {}).get("taskId"),
		"ranked": [entry.get("taskId") for entry in preview.get("rankedEligible") or []],
	}
	assert status == 200 and preview.get("reserved") is False, out
	assert out["preview"]["selected"] == (out["preview"]["ranked"] or [None])[0], out

	status, empty_actor = _api_status_json(server, "POST", f"/api/tasks/{task_id}/claim", {"leaseTtlSeconds": 3600})
	out["claim_without_actor_status"] = status
	assert status == 400, out

	free = _api_json(server, f"/api/tasks/{task_id}/eligibility?actor=Ilargia")
	out["pristine_claim_state"] = free.get("claimState")
	assert free.get("claimState") == "free", free

	status, claimed = _api_status_json(
		server, "POST", f"/api/tasks/{task_id}/claim", {"actor": "Ilargia", "leaseTtlSeconds": 3600})
	generation = claimed.get("generation")
	lease = claimed.get("leaseExpiresAtUnix")
	out["winner_claim"] = {"status": status, "generation": generation, "lease": lease}
	assert status == 200 and generation is not None, claimed

	for_ane = _api_json(server, f"/api/tasks/{task_id}/eligibility?actor=Ane")
	out["loser_view"] = {"claimState": for_ane.get("claimState"), "holder": for_ane.get("claimHolderSubject"),
						  "eligible": for_ane.get("eligible")}
	assert for_ane.get("claimState") == "held-by-other" and for_ane.get("claimHolderSubject") == "Ilargia", for_ane

	loser_statuses: dict[str, Any] = {}
	for label, path, payload in (
		("claim", f"/api/tasks/{task_id}/claim", {"actor": "Ane", "leaseTtlSeconds": 3600}),
		("renew", f"/api/tasks/{task_id}/renew", {"actor": "Ane", "generation": generation, "leaseTtlSeconds": 3600}),
		("release", f"/api/tasks/{task_id}/release", {"actor": "Ane", "generation": generation}),
	):
		st, _body = _api_status_json(server, "POST", path, payload)
		loser_statuses[label] = st
	out["loser_attempts"] = loser_statuses
	assert loser_statuses["claim"] == 409, loser_statuses
	assert loser_statuses["renew"] in (400, 409) and loser_statuses["release"] in (400, 409), loser_statuses

	st, _body = _api_status_json(server, "POST", f"/api/tasks/{task_id}/renew",
						  {"actor": "Ilargia", "generation": generation + 9, "leaseTtlSeconds": 3600})
	out["wrong_generation_renew_status"] = st
	assert st in (400, 409), st

	after = _api_json(server, f"/api/tasks/{task_id}/eligibility?actor=Ilargia")
	out["lease_unchanged_after_refusals"] = after.get("leaseExpiresAtUnix") == lease and after.get("claimState") == "held-by-you"
	assert out["lease_unchanged_after_refusals"], after

	st, _body = _api_status_json(server, "POST", f"/api/tasks/{task_id}/release", {"actor": "Ilargia", "generation": generation})
	out["winner_release_status"] = st
	assert st == 200, st
	released = _api_json(server, f"/api/tasks/{task_id}/eligibility?actor=Ilargia")
	out["state_after_release"] = released.get("claimState")
	assert released.get("claimState") in ("free", "released"), released

	st, short = _api_status_json(server, "POST", f"/api/tasks/{task_id}/claim", {"actor": "Ilargia", "leaseTtlSeconds": 1})
	short_generation = short.get("generation")
	out["short_claim_status"] = st
	assert st == 200 and short_generation is not None, short
	time.sleep(1.3)
	expired = _api_json(server, f"/api/tasks/{task_id}/eligibility?actor=Ilargia")
	out["expired_state"] = expired.get("claimState")
	assert expired.get("claimState") == "expired", expired
	st, _body = _api_status_json(server, "POST", f"/api/tasks/{task_id}/renew",
						  {"actor": "Ilargia", "generation": short_generation, "leaseTtlSeconds": 3600})
	out["expired_renew_status"] = st
	assert st in (400, 409), st
	still = _api_json(server, f"/api/tasks/{task_id}/eligibility?actor=Ilargia")
	out["still_expired_after_renew_attempt"] = still.get("claimState") == "expired"
	assert out["still_expired_after_renew_attempt"], still

	st, takeover = _api_status_json(server, "POST", f"/api/tasks/{task_id}/claim", {"actor": "Ane", "leaseTtlSeconds": 3600})
	out["takeover_after_expiry"] = {"status": st, "holder": takeover.get("holderSubject")}
	assert st == 200 and takeover.get("holderSubject") == "Ane", takeover
	st, _body = _api_status_json(server, "POST", f"/api/tasks/{task_id}/release",
						  {"actor": "Ane", "generation": takeover.get("generation")})
	out["takeover_release_status"] = st
	assert st == 200, st
	checks = {
		"next_without_actor_400": out["next_without_actor_status"] == 400,
		"preview_reserves_nothing": out["preview"]["reserved"] is False,
		"preview_selected_is_ranked_first": out["preview"]["selected"] == (out["preview"]["ranked"] or [None])[0],
		"claim_without_actor_400": out["claim_without_actor_status"] == 400,
		"loser_claim_409": out["loser_attempts"]["claim"] == 409,
		"loser_renew_release_refused": out["loser_attempts"]["renew"] in (400, 409) and out["loser_attempts"]["release"] in (400, 409),
		"wrong_generation_renew_refused": out["wrong_generation_renew_status"] in (400, 409),
		"lease_unchanged_after_refusals": out["lease_unchanged_after_refusals"],
		"winner_release_200": out["winner_release_status"] == 200,
		"expired_state_after_ttl": out["expired_state"] == "expired",
		"expired_renew_refused": out["expired_renew_status"] in (400, 409),
		"still_expired_after_renew_attempt": out["still_expired_after_renew_attempt"],
		"takeover_after_expiry_200": out["takeover_after_expiry"]["status"] == 200,
		"takeover_release_200": out["takeover_release_status"] == 200,
	}
	return {"checks": checks, "detail": out}



EXCEPTIONS = [
	"Region entregada (AC5): recorte de contenido x=[234,W) escritorio / x=[0,W) movil, y=[0,H) en las seis filas R9-17 (mine/agents en Visual.csv y Recorridos.csv). El rail (R9-02) queda fuera; el topbar compartido (R9-03) entra en el recorte y su residuo vive en el resto medido.",
	"Topbar en mine (dato del marco, no presentacion): la ruta my-work vive bajo el proyecto activo, asi que la pastilla de ambito del marco compartido nombra «Hodei Boards» donde el prototipo global pinta «Todos los proyectos». El pool si es multiproyecto (las cinco tarjetas lo prueban); la miga es el dato del proyecto activo del marco R9-03 y su coste vive en la banda cabecera y en el resto.",
	"Ambito en agents (dato servido, no presentacion): el candidato pinta «Coordinación local · <actor>» donde el prototipo/simula «Simulación local · <actor>». La seleccion de actor se declara sin conceder permisos y el perfil servido es real; por eso scope queda fuera de las claves de borde y su coste vive en el slice ambito.",
	"Capsula de contexto (dato servido, no presentacion): la caja proyecta la forma del prototipo desde campos servidos (tarea, elegibilidad, evidencias); el boton JSON descarga la capsula Rust completa (GET /context). Transformaciones por campo frente al prototipo (agContext/agWhy de referencia/Hodei-Boards-Studio-Montanas.html): «impedimentos» lleva los codigos bloqueantes servidos filtrados en cliente (ver la excepcion siguiente), no las frases humanas locales del prototipo («Fuera de la cola», «Reserva de X», «Espera a KEY», «Falta respuesta»); «criterio» reza «Disponibilidad, prioridad y número. Selección servida por Rust.» donde el prototipo dice «Cálculo local.»; «reserva» conserva las claves del claim del prototipo ({actor, until, generation}) pero con el titular y el vencimiento servidos (until en epoch ms desde el lease servido) y null cuando la reserva esta libre o liberada; «evidencias» proyecta [{text, estado}] con estado en {Pendiente, Aceptada, Revisar vigencia} donde el prototipo pinta [{text, rev, accepted}]: el rev se descarta, el booleano accepted pasa a estado derivado y aparece el tercer estado desde la vigencia servida; «revision» lleva el hash de revision servido donde el prototipo pinta su contador numerico t.rev; «id» es el ordinal servido solo cuando la tarea lo expone; «prioridad» va capitalizada desde el dato servido o null; «dependencias» son los ids servidos tal cual (el prototipo resuelve refs con «?» si falta la tarea); «documentos» son los titulos servidos (con el id como repliegue); «proyecto» es el nombre del proyecto activo servido. El interior del pre vive en el slice capsula_pre.",
	"Impedimentos del panel de Agentes (conjunto bloqueante filtrado en cliente): StudioAgents descarta del informe de elegibilidad los codigos no bloqueantes (dependencies-resolved, local-profile-unverified, no-confirmed-reservation, held-by-you, reservation-released, lease-expired, status-not-initial, authorized) y muestra solo el resto, unidos por « · » (codigos servidos, no frases del prototipo). Consecuencia declarada: una tarea En curso lleva status-not-initial, no es elegible como siguiente por el motor (preview_next exige estado inicial), pero ese codigo cuenta como no bloqueante, asi que el panel puede mostrar «Sin impedimentos bloqueantes» (texto acotado desde el parche 0108) con Reservar activo: es reclamable por el endpoint de claims, no «siguiente sin mas». CanReserve usa el mismo conjunto filtrado.",
	"Conteo del catalogo (dato servido): la pestana lee el numero real de GET /api/capabilities/discover en cada carga; en el perfil local servido coincide con las 52 entradas del catalogo R9-18.",
	"Sin Transferir ni Relevo (contrato Rust): no existe operacion de transferencia de reserva; el camino real es liberar y que el nuevo actor reserve. Los botones solo aparecen en el estado reservado por el propio actor, fuera de la captura prístina (donde hay un unico Reservar 30 min, como en la referencia).",
	"Filtro Listas para empezar (semantica de dato): el candidato aplica el isReady servido por Rust; el prototipo deriva impedimentos locales (bloqueos y reserva ajena). Con el filtro desactivado, como en la captura prístina, no hay diferencia; activado, el conjunto puede diferir por denominacion del servidor, no por presentacion.",
	"Suelo del rasterizador del kit en agents (medido sin candidato, kit frente a prototipo local en este Chromium; ver same_rasterizer_kit_vs_local): 1440x900 = 11982 px (1,104 % de la region), 1280x720 = 7863 px (1,044 %), 390x844 = 0 px. La diferencia vive solo en capsule_pre (la fuente mono del kit no es la ui-monospace local) y por si sola supera el presupuesto del 1 % en escritorio: es suelo del rasterizador del kit, no presentacion del candidato (candidato frente a prototipo local: ver slices).",
	"Héroe y capsula de agents (dato del motor, no presentacion): el siguiente servido por preview_next es HOD-101 (prioridad alta, estado inicial, sin bloqueos servidos), donde el prototipo pinta HOD-105 (en curso, fuera de la elegibilidad inicial del motor y con dependencias cruzadas que la semilla Rust no traduce). Se conservan los slices siguiente, selector_tarea, prioridad y capsula_pre con su coste medido; el resto de la superficie coincide en rects y en color plano.",
	"Residuo de iconos (presentacion): el trazo de los iconos inline del candidato frente a los glifos del kit puede dejar residuo en botones con icono; se aisla por slice tras la primera corrida y, si supera el presupuesto, se propone excepcion acotada con la causa medida (presentacion, no dato).",
]

NOT_RUN = [
	"Lector de pantalla real sobre ambas superficies: no ejecutado (sin lector en el arnes); la estructura (landmarks, aria-pressed, titulos de dialogo) se ejercita por DOM en los recorridos.",
	"Pintura del anillo de foco: el foco inicial y la navegacion por teclado no se asertan en pixeles; los controles ejercitados reciben foco real en los recorridos sin verificar el anillo pintado.",
	"Perfil hosted gated en navegador: este arnes sirve el perfil local, asi que el recorrido de navegador hosted no se ejecuta; la rama hosted de GET /api/work/next queda cubierta por el focal HTTP persistido compat/evidence/hdb-324/work-next-hosted.txt (hosted_claims::authority::work_next_hosted_principal_rules_over_actor_param: servidor gated con politica v2 por principal, sin ?actor= manda el principal, ?actor= ajeno ignorado, cuenta ajena con el mismo 404 uniforme) y el resto de la superficie hosted por la cobertura hosted_claims existente; no se afirma recorrido de navegador hosted.",
	"Modo de un solo proyecto: la evidencia corre sobre el servidor workspace de tres proyectos; sin proyecto hermano no hay corpus transversal que probar.",
	"Transporte de reserva entre actores (transfer): no existe operacion en el contrato Rust; el relevo real es liberar + reservar por el nuevo actor (ver EXCEPTIONS).",
	"Correccion independiente del cotejo numerico: pendiente (revisor distinto del implementador); el arnes deja el metodo y el recibo para esa lectura.",
]

RISKS = [
	"La seleccion de actor es contexto de coordinacion: en local el ?actor= nombra al titular que escriben los claims por contrato, y en hosted el servidor lo ignora en favor del principal verificado; ningun gate lee la seleccion del cliente como permiso (verificado por los negativos: perdedor 409, sin actor 400, lease vencido sin renovacion).",
	"La competicion es real y de un solo ganador: el segundo claim recibe 409 y la UI al perdedor no le ofrece accion (solo el titular modifica la reserva); el titular y la vigencia se releyeron por CLI (task explain --json) y coinciden con la API.",
	"Un lease vencido deja de renovar para su titular y la tarea vuelve a ser reservable (tomada en los negativos API con TTL de 1 s); el panel pinta «caducada <fecha>» desde el vencimiento servido.",
	"Arrastres entre proyectos en Mi trabajo: el tablero mueve por el cliente del proyecto activo (reorder/move del proyecto HOD); abrir una tarea hermana navega a su ficha en el proyecto propietario (como en Flujo). El recorrido arrastre_cruzado_mine arrastra ND-101 a otro carril con eventos reales de drag y comprueba el rechazo visible (alerta del tablero) con el arbol del workspace byte a byte sin cambios: no hay escritura cruzada silenciosa ni exito acreditado.",
	"El heroe task.next lo ordena el motor Rust (prioridad, dependientes, ordinal); si ese orden difiere del calculo local del prototipo en otra semilla, manda Rust por contrato y la diferencia seria de dato (criterio), no de presentacion.",
	"La capsula visible es una proyeccion de los datos servidos en la forma del prototipo; la capsula completa de Rust se sirve por GET /context y por el boton JSON, y puede diferir en forma (esquema Rust) siendo el mismo contenido sustantivo.",
]


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-324" not in line]
	return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB324 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB324 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB324 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb324-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-324",
		"alcance": "R9-17 Mi trabajo por actor y Agentes con la reserva real (tablero Studio en modo mine sobre el pool del actor compartido en todos los proyectos; panel de coordinacion con siguiente tarea servida por GET /api/work/next, motivos y titular/estado/vigencia de la reserva servidos por elegibilidad, reclamar/renovar/liberar por los endpoints de claims existentes, evidencias y capsula de contexto) sobre task_claims.rs y el journal de claims",
		"metodo": {
			"regions": "mine/agents content crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded; shared topbar R9-03 inside the crop)",
			"bands": "mine: cabecera/resumen/tablero; agents: cabecera/selector/coordinacion/evidencias_capsula, cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is MINE_EDGE_KEYS / AGENTS_EDGE_KEYS only (agents scope label excluded: served wording, measured in its slice)",
			"flats": "median RGB patches within +/-5 per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel in Playwright over the workspace lab copy with two browser contexts competing for HOD-105 (winner claims in the UI; loser Ane sees holder-only and its direct claim/renew/release attempts are refused 409/non-200 without moving the lease); holder and lease re-read by CLI (task explain --json) and API after every claim step; actor switch empties the previous selection/context and closes the open detail panel (stash-and-close); cross-project drag of ND-101 in mine rejected visibly with the workspace tree unchanged; hosted /api/work/next covered by the persisted HTTP focal work-next-hosted.txt (not a browser journey); claim on HOD-106 enters and leaves the Mi trabajo pool with its lock; evidence add/accept re-read by API with the evidence store diffed and the task tree unchanged; API negatives (next without actor 400, preview reserves nothing, wrong-generation renew, expired lease cannot renew and is taken over); classic-frame control renders MyWorkPage",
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
			"r9_17_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-17"),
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
		seed_note = "sin ajuste de semilla para R9-17: el constructor compartido ya importa el claim de HOD-104 (Ada) y deja HOD-105 libre como siguiente tarea del heroe"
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
				doc_dump = coordination_dump(server1, Path(binary), master, id_map)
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
		receipt["coordination_dump"] = doc_dump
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
			"mine/agents regions within R9-17 tolerances and journeys pass"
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
		print(f"HDB324 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB324 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB324 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB324 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB324-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-324", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb324-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/mine-1440.png"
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

		with tempfile.TemporaryDirectory(prefix="hdb324-region-") as tmp:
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
			ok_same = region_compare324(ref_p, same_p, (0, 0, 400, 200), "mine")
			ok_shift = region_compare324(ref_p, shifted_p, (0, 0, 400, 200), "mine")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			empty_land = {"title": {"x": 20, "y": 20, "w": 40, "h": 20}}
			proto_land = dict(empty_land)
			cand_land = dict(empty_land)
			ok_sliced = region_compare324(ref_p, sliced_p, (0, 0, 400, 200), "mine", None, proto_land, cand_land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-title", groups.get("titulo", {}).get("pixels_over") == 800, str(groups.get("titulo", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB324-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB324-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB324-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB324-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB324-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB324-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB324-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-17 planning harness and receipt (HDB-324).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB324_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-324")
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
