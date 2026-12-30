#!/usr/bin/env python3
"""R9-06 portfolio, joint board and add-project harness and receipt (HDB-313).

Extends the R9-03 harness (``hdb310_receipt.py``), which extends R9-07,
R9-04, R9-02 and R9-01: the same kit reference verification, seed
builder and isolation discipline, plus the delivered organize-drawer
regions («Organizar tareas» filters, «Mis vistas» actor views), the
batch-selection region of the board, and real journeys with CLI
readback: apply a filter draft and cotejar IDs/order with
``task list``, save and reopen a view cotejado with
``work saved-queries execute`` (API and CLI), hide part of the
selection and confirm a visible-only batch, force a partial
rejection with a stale revision and retry only the failed tasks,
archive visibly, and the classic-presentation fallback.

Exit-code contract (no false successes), mirroring HDB-310:

- ``0`` — harness integrity holds (references verify, seed/CLI agrees,
  both capture runs agree, journeys executed, negatives detected). The
  product verdict lives in the receipt; ``--strict-product`` also exits
  ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):

- ``filtros`` / ``vistas``: the organize drawer itself — desktop
  ``x=[W-540,W)``, ``y=[0,H)``; mobile the full viewport. The exact
  box is cut from the prototype panel rect measured locally. The
  dimmed board under the backdrop is not compared here.
- ``lote``: the HDB-311 board region (main area below the topbar)
  with every visible task selected, the state of the kit reference;
  its element slices separate the R9-05 summary controls from the
  R9-04 surface they ride on.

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
from hdb308_seed import build_seed, created_id, init_project, run_cli  # noqa: E402
from hdb309_receipt import WsServer, inter_woff2_fingerprint, served_inter_fingerprint, style_probe  # noqa: E402
from hdb311_receipt import _pixel_box, _rect_delta, flat_compare  # noqa: E402
from hdb311_receipt import CANDIDATE_LANDMARKS_JS as CAND_LOTE_BASE_JS  # noqa: E402
from hdb311_receipt import CANDIDATE_STYLE_SELECTORS as CAND_STYLE_SELECTORS_311  # noqa: E402
from hdb311_receipt import PROTO_LANDMARKS_JS as PROTO_LOTE_BASE_JS  # noqa: E402
from hdb311_receipt import PROTOTYPE_STYLE_SELECTORS as PROTO_STYLE_SELECTORS_311  # noqa: E402
from hdb311_receipt import bands_from_landmarks as bands_from_landmarks311  # noqa: E402
from hdb311_receipt import flat_points as flat_points311  # noqa: E402
from hdb311_receipt import region_box as region_box311  # noqa: E402

STATES = ["portfolio", "multi", "alta"]
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
PANEL_WIDTH = 540
ACTOR = "Ilargia"
VIEW_NAME = "R9-05 Ilargia"


def _round_rect_right(rect: dict[str, Any]) -> int:
	return int(round(float(rect["x"]) + float(rect["w"])))



def region_box(state: str, width: int, height: int,
               proto: dict[str, Any]) -> tuple[int, int, int, int]:
	"""Delivered region (x0, y0, x1, y1) cut from measured prototype rects."""
	if state == "alta":
		panel = proto.get("panel") or {}
		x0 = int(round(float(panel.get("x", width - PANEL_WIDTH))))
		return (x0, 0, width, height)
	ws = proto.get("workspace") or {}
	if ws:
		x0 = int(round(float(ws["x"])))
		y0 = int(round(float(ws["y"])))
		if state == "portfolio":
			cards = proto.get("cards") or []
			if cards:
				last = cards[-1]
				y1 = int(round(float(last["y"]) + float(last["h"])))
				return (x0, y0, width, min(height, y1))
		return (x0, y0, width, height)
	return (234 if width > 390 else 0, 60 if width > 390 else 100, width, height)


def edge_tolerance(width: int) -> float:
	return 6.0 if width <= 390 else 4.0


def _band_int(landmarks: dict[str, Any], key: str, fallback: int) -> int:
	rect = landmarks.get(key) or {}
	return int(round(float(rect["y"]))) if rect else fallback


def _rect_bottom(landmarks: dict[str, Any], key: str, fallback: int) -> int:
	rect = landmarks.get(key) or {}
	return int(round(float(rect["y"]) + float(rect["h"]))) if rect else fallback



def bands_from_landmarks(state: str, landmarks: dict[str, Any],
                         width: int, height: int) -> list[tuple[str, int, int]]:
	"""Diagnostic band rows cut at measured prototype landmark edges."""
	ws = landmarks.get("workspace") or {}
	top = int(round(float(ws.get("y", 60))))
	if state == "portfolio":
		summary_top = _band_int(landmarks, "summary", top + 90)
		cards = landmarks.get("cards") or []
		cards_top = int(round(float(cards[0]["y"]))) if cards else summary_top + 40
		return [
			("cabecera", top, summary_top),
			("resumen", summary_top, cards_top),
			("tarjetas", cards_top, height),
		]
	if state == "multi":
		tabs_top = _band_int(landmarks, "tab_board", top + 100)
		summary_top = _band_int(landmarks, "summary_small", tabs_top + 60)
		lane_top = _band_int(landmarks, "lane_head", summary_top + 40)
		return [
			("cabecera", top, tabs_top),
			("pestanas", tabs_top, summary_top),
			("resumen", summary_top, lane_top),
			("contenido", lane_top, height),
		]
	head_bottom = _rect_bottom(landmarks, "head", 68)
	save = landmarks.get("save") or {}
	save_top = int(round(float(save["y"]))) if save else head_bottom + 300
	return [
		("cabecera", 0, head_bottom),
		("campos", head_bottom, save_top),
		("acciones", save_top, height),
	]



def flat_points(state: str, landmarks: dict[str, Any], width: int,
                height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	if state == "alta":
		panel = landmarks.get("panel")
		head = landmarks.get("head")
		if panel and head:
			points["panel_paper"] = (float(head["x"]) + float(head["w"]) - 120.0,
			                         float(head["y"]) + 6.0)
		name = landmarks.get("name")
		if name:
			points["field_paper"] = (float(name["x"]) + float(name["w"]) - 5.0,
			                         float(name["y"]) + float(name["h"]) / 2.0)
		button = landmarks.get("save")
		if button:
			points["main_purple"] = (float(button["x"]) + 6.0,
			                         float(button["y"]) + float(button["h"]) / 2.0)
	elif state == "portfolio":
		cards = landmarks.get("cards") or []
		if cards:
			points["card_paper"] = (float(cards[0]["x"]) + float(cards[0]["w"]) - 8.0,
			                      float(cards[0]["y"]) + 8.0)
		button = landmarks.get("add_btn")
		if button:
			points["main_purple"] = (float(button["x"]) + 6.0,
			                         float(button["y"]) + float(button["h"]) / 2.0)
		joint = landmarks.get("joint_btn")
		if joint:
			points["joint_paper"] = (float(joint["x"]) + float(joint["w"]) - 5.0,
			                        float(joint["y"]) + float(joint["h"]) / 2.0)
	else:
		cards = landmarks.get("cards") or {}
		first = cards.get("HOD-101") if isinstance(cards, dict) else None
		if first:
			points["card_paper"] = (float(first["x"]) + float(first["w"]) - 8.0,
			                      float(first["y"]) + 8.0)
		button = landmarks.get("new_btn")
		if button:
			points["main_purple"] = (float(button["x"]) + 6.0,
			                         float(button["y"]) + float(button["h"]) / 2.0)
	return {
		name: (cx, cy)
		for name, (cx, cy) in points.items()
		if 2.0 <= cx <= width - 3.0 and 2.0 <= cy <= height - 3.0
	}


def _one(source: dict[str, Any], key: str) -> list[Any]:
	rect = source.get(key)
	return [rect] if rect else []


def _card_gap_rects(cards: dict[str, Any]) -> list[dict[str, Any]]:
	"""Vertical gap strips between successive cards in each column."""
	columns: dict[int, list[dict[str, Any]]] = {}
	for rect in (cards or {}).values():
		if rect:
			columns.setdefault(round(float(rect["x"]) / 100.0), []).append(rect)
	gaps: list[dict[str, Any]] = []
	for column in columns.values():
		ordered = sorted(column, key=lambda r: float(r["y"]))
		for prev, nxt in zip(ordered, ordered[1:]):
			top = float(prev["y"]) + float(prev["h"])
			bottom = float(nxt["y"])
			if bottom > top:
				gaps.append({
					"x": min(float(prev["x"]), float(nxt["x"])),
					"y": top,
					"w": max(float(prev["w"]), float(nxt["w"])),
					"h": bottom - top,
				})
	return gaps



def _slice_groups(state: str, proto: dict[str, Any],
                  cand: dict[str, Any]) -> list[tuple[str, list[Any], list[Any]]]:
	"""Ordered (name, prototype rects, candidate rects) slice groups."""
	if state == "portfolio":
		proto_cards = list(proto.get("cards") or [])
		cand_cards = list(cand.get("cards") or [])
		def card(i):
			return ([proto_cards[i]] if i < len(proto_cards) else [],
			        [cand_cards[i]] if i < len(cand_cards) else [])
		c0p, c0c = card(0)
		c1p, c1c = card(1)
		c2p, c2c = card(2)
		groups = [
			("cabecera", _one(proto, "title") + _one(proto, "add_btn"),
			 _one(cand, "title") + _one(cand, "add_btn")),
			("resumen", _one(proto, "summary") + _one(proto, "joint_btn"),
			 _one(cand, "summary") + _one(cand, "joint_btn")),
			("linea_repo", list(proto.get("repo_lines") or []), list(cand.get("repo_lines") or [])),
			("pildora_git", list(proto.get("git_pills") or []), list(cand.get("git_pills") or [])),
			("hueco_iteracion", list(proto.get("iteration_marks") or []), list(cand.get("iteration_marks") or [])),
			("tarjeta_hod", c0p, c0c),
			("tarjeta_pk", c1p, c1c),
			("tarjeta_nd", c2p, c2c),
			("resto_region", _one(proto, "workspace"), _one(cand, "workspace")),
		]
	elif state == "multi":
		proto_cards = proto.get("cards") or {}
		cand_cards = cand.get("cards") or {}
		named = ("HOD-101", "HOD-102", "HOD-104", "HOD-105", "HOD-106")
		def pair(tid: str) -> tuple[list[Any], list[Any]]:
			return _one(proto_cards, tid), _one(cand_cards, tid)
		proto_101_102 = pair("HOD-101")[0] + pair("HOD-102")[0]
		cand_101_102 = pair("HOD-101")[1] + pair("HOD-102")[1]
		proto_104, cand_104 = pair("HOD-104")
		proto_105, cand_105 = pair("HOD-105")
		proto_106, cand_106 = pair("HOD-106")
		other_ids = sorted((set(proto_cards) | set(cand_cards)) - set(named))
		groups = [
			("cabecera", _one(proto, "title") + _one(proto, "new_btn"),
			 _one(cand, "title") + _one(cand, "new_btn")),
			("pestanas", _one(proto, "tab_board") + _one(proto, "tab_list")
			 + _one(proto, "solo_btn") + _one(proto, "ready_btn")
			 + _one(proto, "filter_btn") + _one(proto, "views_btn"),
			 _one(cand, "tab_board") + _one(cand, "tab_list")
			 + _one(cand, "solo_btn") + _one(cand, "ready_btn")
			 + _one(cand, "filter_btn") + _one(cand, "views_btn")),
			("resumen", _one(proto, "summary_small") + _one(proto, "select_visible"),
			 _one(cand, "summary_small") + _one(cand, "select_visible")),
			("lane_heads", _one(proto, "lane_head"), _one(cand, "lane_head")),
			("hod101_hod102_cards", proto_101_102, cand_101_102),
			("hod104_zone", proto_104, cand_104),
			("hod105_card", proto_105, cand_105),
			("hod106_card", proto_106, cand_106),
			*[(f"other_{tid}", _one(proto_cards, tid), _one(cand_cards, tid)) for tid in other_ids],
			("resto_region", _one(proto, "workspace"), _one(cand, "workspace")),
		]
	else:
		groups = [
			("cabecera", _one(proto, "head") + _one(proto, "title") + _one(proto, "close"),
			 _one(cand, "head") + _one(cand, "title") + _one(cand, "close")),
			("nombre", _one(proto, "name"), _one(cand, "name")),
			("prefijo", _one(proto, "prefix"), _one(cand, "prefix")),
			("repo", _one(proto, "repo"), _one(cand, "repo")),
			("equipo", _one(proto, "team"), _one(cand, "team")),
			("iteracion", _one(proto, "iteration"), _one(cand, "iteration")),
			("definicion", _one(proto, "dod"), _one(cand, "dod")),
			("acciones", _one(proto, "save"), _one(cand, "save")),
			("resto_region", _one(proto, "panel"), _one(cand, "panel")),
		]
	return [(name, [r for r in rects if r], [r for r in cand_rects if r])
	        for name, rects, cand_rects in groups]


def element_slice_counts(diff: Any, box: tuple[int, int, int, int],
                         proto: dict[str, Any], cand: dict[str, Any],
                         state: str) -> dict[str, Any]:
	"""Masked pixel attribution over the candidate/prototype union, in order.

	Each pixel over the threshold is attributed to the first slice group
	whose rounded prototype-or-candidate rects (clipped to the delivered
	region) contain it, so a card shifted by a few pixels attributes its
	differing strip to its own group instead of leaking it into the
	remainder. Groups plus remainder reconcile exactly with the region
	total even where rects overlap.
	"""
	import numpy as np

	rx0, ry0 = box[0], box[1]
	claimed = np.zeros(diff.shape, dtype=bool)
	out: dict[str, Any] = {}
	total = 0
	for name, proto_rects, cand_rects in _slice_groups(state, proto, cand):
		mask = np.zeros(diff.shape, dtype=bool)
		entries = []
		sourced = ([(rect, "prototype") for rect in proto_rects]
		           + [(rect, "candidate") for rect in cand_rects])
		for rect, source in sourced:
			pixel_box = _pixel_box(rect, box)
			if pixel_box is None:
				entries.append({"rect": rect, "source": source, "pixel_box": None, "pixels_over": 0})
				continue
			cx0, cy0 = pixel_box[0] - rx0, pixel_box[1] - ry0
			cx1, cy1 = pixel_box[2] - rx0, pixel_box[3] - ry0
			mask[cy0:cy1, cx0:cx1] = True
			entries.append({"rect": rect, "source": source, "pixel_box": pixel_box})
		fresh = mask & ~claimed
		count = int((diff & fresh).sum())
		if len(entries) == 1:
			entries[0]["pixels_over"] = count
		elif len(entries) > 1:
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
		out[name] = {"rects": entries, "pixels_over": count}
	region_total = int(diff.sum())
	result: dict[str, Any] = {
		"method": (
			"pixels with max RGB diff > threshold inside rounded prototype-or-candidate "
			"DOM rects (union) clipped to the delivered region, attributed in order "
			"(" + "/".join(name for name, _, _ in _slice_groups(state, proto, cand)) +
			") with a claimed mask"),
		"groups": out,
		"sum_pixels_over": total,
		"region_pixels_over": region_total,
		"remainder_pixels_over": region_total - total,
		"remainder_note": (
			"El ultimo grupo (resto_region) cubre el rect completo de la region por "
			"construccion, asi que remainder_pixels_over es 0 por construccion y no "
			"una medicion independiente: el residuo medido es el conteo de pixels del "
			"propio grupo resto_region (fondo y huecos no contenidos en ningun rect de "
		"elemento), y la suma de todos los grupos cuadra con el total de la region."),
	}
	if state == "lote":
		proto_card = ((proto.get("elements") or {}).get("cards") or {}).get("HOD-104")
		cand_card = ((cand.get("elements") or {}).get("cards") or {}).get("HOD-104")
		if proto_card and cand_card and "hod104_zone" in out:
			proto_h = float(proto_card["h"])
			cand_h = float(cand_card["h"])
			out["hod104_zone"]["prototype_height_px"] = round(proto_h, 2)
			out["hod104_zone"]["candidate_height_px"] = round(cand_h, 2)
			out["hod104_zone"]["delta_candidate_minus_prototype_px"] = round(cand_h - proto_h, 2)
			out["hod104_zone"]["candidate_dy_px"] = round(float(cand_card["y"]) - float(proto_card["y"]), 2)
		remainder_mask = diff & ~claimed
		if int(remainder_mask.sum()) > 0:
			heads = (proto.get("elements") or {}).get("lane_heads") or []
			centers = sorted(float(h["x"]) + float(h["w"]) / 2.0 for h in heads if h)
			width_px = box[2] - box[0]
			if len(centers) >= 2:
				bounds = [0.0] + [(a + b) / 2.0 - box[0] for a, b in zip(centers, centers[1:])] + [float(width_px)]
			else:
				bounds = [0.0, width_px / 3.0, 2.0 * width_px / 3.0, float(width_px)]
			by_column: dict[str, int] = {}
			labels = ["left", "middle", "right"][: len(bounds) - 1]
			for label, xa, xb in zip(labels, bounds, bounds[1:]):
				by_column[label] = int(remainder_mask[:, int(xa):int(xb)].sum())
			rows, cols = np.where(remainder_mask)
			result["remainder_by_column"] = by_column
			result["remainder_bbox_region"] = [
				int(box[0] + cols.min()), int(box[1] + rows.min()),
				int(box[0] + cols.max()) + 1, int(box[1] + rows.max()) + 1,
			]
		else:
			result["remainder_by_column"] = {"left": 0, "middle": 0, "right": 0}
			result["remainder_bbox_region"] = None
	return result



def region_compare312(reference: Path, candidate: Path, box: tuple[int, int, int, int],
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
			"bands": "portfolio: cabecera/resumen/tarjetas; multi: cabecera/pestanas/resumen/contenido; alta: cabecera/campos/acciones, cut at DOM landmarks measured on the locally rendered prototype",
		"element_slices": slices,
		"outlier_bbox": outlier,
	}


PROTO_PORTFOLIO_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byText = (t) => Array.from(document.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith(t) && b.getBoundingClientRect().width > 0);
  const cards = Array.from(document.querySelectorAll('.tri .box'));
  return {
    workspace: rect(document.querySelector('#workspace')),
    title: rect(Array.from(document.querySelectorAll('h1')).find(h => (h.textContent || '').trim() === 'Cartera')),
    add_btn: rect(byText('Añadir proyecto')),
    summary: rect(Array.from(document.querySelectorAll('span')).find(s => (s.textContent || '').includes('tareas en'))),
    joint_btn: rect(byText('Tablero conjunto')),
    cards: cards.map(r => rect(r)),
    repo_lines: cards.map(c => rect(c.querySelector('small'))),
    git_pills: cards.map(c => rect(Array.from(c.querySelectorAll('span')).find(s => (s.textContent || '').trim().startsWith('Git ·')))),
    iteration_marks: cards.map(c => rect(Array.from(c.querySelectorAll('small')).find(s => (s.textContent || '').includes('Ciclo')))),
  };
}
"""

PROTO_MULTI_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byText = (t) => Array.from(document.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith(t) && b.getBoundingClientRect().width > 0);
  const cards = {};
  for (const el of document.querySelectorAll('.taskcard[data-task]')) cards[el.getAttribute('data-task')] = rect(el);
  return {
    workspace: rect(document.querySelector('#workspace')),
    title: rect(Array.from(document.querySelectorAll('h1')).find(h => (h.textContent || '').trim() === 'Tablero multiproyecto')),
    new_btn: rect(byText('Nueva tarea')),
    tab_board: rect(byText('Tablero')),
    tab_list: rect(byText('Lista')),
    solo_btn: rect(byText('Solo')),
    ready_btn: rect(byText('Listas para empezar')),
    filter_btn: rect(byText('Filtros')),
    views_btn: rect(byText('Vistas')),
    summary_small: rect(Array.from(document.querySelectorAll('small')).find(s => (s.textContent || '').includes('visibles'))),
    select_visible: rect(byText('Seleccionar visibles')),
    lane_head: rect(document.querySelector('.lane > .row')),
    cards,
  };
}
"""

PROTO_ALTA_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const panel = document.querySelector('#panel');
  const btnByText = (t) => panel ? Array.from(panel.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith(t)) : null;
  return {
    panel: rect(panel),
    head: rect(document.querySelector('#modalhead')),
    title: rect(document.querySelector('#modalTitle')),
    close: rect(btnByText('Cerrar')),
    name: rect(document.querySelector('#pname')),
    prefix: rect(document.querySelector('#pprefix')),
    repo: rect(document.querySelector('#prepo')),
    team: rect(document.querySelector('#pteam')),
    iteration: rect(document.querySelector('#piteration')),
    dod: rect(document.querySelector('#pdod')),
    save: rect(btnByText('Guardar proyecto')),
  };
}
"""

CAND_PORTFOLIO_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const root = byId('studio-portfolio');
  return {
    workspace: rect(root ? root.querySelector('.studio-board-workspace') : null),
    title: rect(root ? root.querySelector('h1') : null),
    add_btn: rect(byId('studio-add-project-open')),
    summary: rect(byId('studio-portfolio-summary')),
    joint_btn: rect(byId('studio-joint-board-open')),
    cards: Array.from(document.querySelectorAll('[data-testid="studio-portfolio-card"]')).map(r => rect(r)),
    repo_lines: Array.from(document.querySelectorAll('[data-testid="studio-portfolio-card"]')).map(c => rect(c.querySelector('small'))),
    git_pills: Array.from(document.querySelectorAll('[data-testid="studio-portfolio-card"]')).map(c => rect(Array.from(c.querySelectorAll('span')).find(s => (s.textContent || '').trim().startsWith('Git ·')))),
    iteration_marks: Array.from(document.querySelectorAll('[data-testid="studio-portfolio-card"]')).map(c => rect(Array.from(c.querySelectorAll('small')).find(s => (s.textContent || '').includes('Ciclo')))),
  };
}
"""

CAND_MULTI_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const root = byId('studio-portfolio');
  const cards = {};
  for (const el of document.querySelectorAll('[data-testid="studio-multi-task-card"]')) {
    const k = el.getAttribute('data-task-key');
    if (k && !cards[k]) cards[k] = rect(el);
  }
  return {
    workspace: rect(root ? root.querySelector('.studio-board-workspace') : null),
    title: rect(root ? root.querySelector('h1') : null),
    new_btn: rect(byId('studio-multi-new-open')),
    tab_board: rect(byId('studio-multi-tab-board')),
    tab_list: rect(byId('studio-multi-tab-list')),
    solo_btn: rect(byId('studio-multi-only')),
    ready_btn: rect(byId('studio-multi-ready')),
    filter_btn: rect(byId('studio-multi-filters')),
    views_btn: rect(byId('studio-multi-views')),
    summary_small: rect(byId('studio-multi-summary')),
    select_visible: rect(byId('studio-multi-select-visible')),
    lane_head: rect(root ? root.querySelector('[data-testid="studio-multi-lane"] .studio-board-lane-head') : null),
    cards,
  };
}
"""

CAND_ALTA_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const panel = byId('studio-add-project-dialog');
  return {
    panel: rect(panel),
    head: rect(panel ? panel.querySelector(':scope > div:first-child') : null),
    title: rect(panel ? panel.querySelector('h2') : null),
    close: rect(panel ? Array.from(panel.querySelectorAll('button')).find(b => b.getAttribute('aria-label') === 'Cerrar') : null),
    name: rect(byId('studio-add-project-name')),
    prefix: rect(byId('studio-add-project-prefix')),
    repo: rect(byId('studio-add-project-path')),
    team: rect(byId('studio-add-project-team')),
    iteration: rect(byId('studio-add-project-iteration')),
    dod: rect(byId('studio-add-project-dod')),
    save: rect(byId('studio-add-project-save')),
  };
}
"""


def edge_compare312(state: str, proto: dict[str, Any], cand: dict[str, Any],
                    width: int) -> dict[str, Any]:
	tol = edge_tolerance(width)
	if state == "portfolio":
		keys = ("title", "add_btn", "joint_btn")
	elif state == "multi":
		keys = ("title", "new_btn", "tab_board", "tab_list", "solo_btn",
		        "ready_btn", "filter_btn", "views_btn", "summary_small",
		        "select_visible", "lane_head")
	elif state == "alta":
		keys = ("panel", "head", "title", "close", "name", "prefix", "repo",
		        "team", "iteration", "dod", "save")
	else:
		keys = ("h1", "tab_board", "summary_button", "summary_small", "lane_head",
		        "first_card", "first_row", "actions_btn", "deselect_btn",
		        "filter_btn", "views_btn")
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	if state == "vistas":
		for label, plist, clist in (("rows", proto.get("rows") or [], cand.get("rows") or []),):
			for i in range(max(len(plist), len(clist))):
				p = plist[i] if i < len(plist) else None
				c = clist[i] if i < len(clist) else None
				d = _rect_delta(p, c)
				deltas[f"{label}_{i}"] = d
				if d["max"] is not None:
					max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2),
	        "pass": bool(max_delta <= tol), "deltas": deltas}



def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
	"""Render the kit prototype portfolio/multi/alta: landmarks and raster check."""
	html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
	outdir = workdir / "proto-local"
	outdir.mkdir(parents=True, exist_ok=True)
	landmarks: dict[str, Any] = {}
	screenshots: dict[str, Path] = {}
	for width, height in VIEWPORTS:
		page = browser.new_page(viewport={"width": width, "height": height}, locale="es-ES",
		                        timezone_id="Europe/Madrid", color_scheme="light")
		try:
			page.clock.set_fixed_time(FIXED_TIME_UTC)
		except Exception:
			pass
		page.goto(html.as_uri())
		page.wait_for_selector(".taskcard", timeout=30000)
		page.wait_for_timeout(900)
		page.evaluate("document.fonts.ready")
		page.evaluate("go('portfolio',1)")
		page.wait_for_timeout(800)
		page.evaluate("document.fonts.ready")
		landmarks[f"portfolio-{width}"] = page.evaluate(PROTO_PORTFOLIO_JS)
		shot = outdir / f"portfolio-{width}.png"
		page.screenshot(path=str(shot), animations="disabled")
		screenshots[f"portfolio-{width}"] = shot
		page.evaluate("across()")
		page.wait_for_timeout(800)
		page.evaluate("document.fonts.ready")
		landmarks[f"multi-{width}"] = page.evaluate(PROTO_MULTI_JS)
		shot2 = outdir / f"multi-{width}.png"
		page.screenshot(path=str(shot2), animations="disabled")
		screenshots[f"multi-{width}"] = shot2
		page.evaluate("go('portfolio',1)")
		page.wait_for_timeout(500)
		page.evaluate("projectForm()")
		page.wait_for_selector("#pname", timeout=10000)
		page.wait_for_timeout(700)
		page.evaluate("document.fonts.ready")
		landmarks[f"alta-{width}"] = page.evaluate(PROTO_ALTA_JS)
		shot3 = outdir / f"alta-{width}.png"
		page.screenshot(path=str(shot3), animations="disabled")
		screenshots[f"alta-{width}"] = shot3
		page.close()
	same_rasterizer: dict[str, Any] = {}
	for key, shot in screenshots.items():
		state, width_s = key.rsplit("-", 1)
		width = int(width_s)
		height = 900 if width == 1440 else 720 if width == 1280 else 844
		box = region_box(state, width, height, landmarks[key])
		subdir = "estados" if state == "alta" else "pantallas"
		reference = kit_root / "referencia" / subdir / f"{key}.png"
		cmp_result = region_compare312(reference, shot, box, state)
		same_rasterizer[key] = {
			"pct_over_threshold": cmp_result.get("pct_over_threshold"),
			"pixels_over": cmp_result.get("pixels_over"),
			"region_pixels": cmp_result.get("region_pixels"),
			"region_box": list(box),
		}
	return {"landmarks": landmarks, "screenshots": screenshots,
	        "styles_board_1440": {}, "same_rasterizer": same_rasterizer}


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
		if key in ("search", "undo", "redo", "theme", "settings", "menu", "close", "add_btn", "joint_btn", "new_btn", "tab_board", "tab_list", "solo_btn", "ready_btn", "filter_btn", "views_btn", "select_visible", "name", "prefix", "repo", "team", "iteration", "dod", "save")
	]
	outside: list[str] = []
	for key, cand_val in cand.items():
		rects = cand_val if isinstance(cand_val, list) else ([cand_val] if cand_val else [])
		for rect in rects:
			if rect and isinstance(rect, dict) and "x" in rect and (rect["x"] < box[0] or rect["y"] < box[1]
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


def _drive_candidate_state(page: Any, state: str) -> None:
	if state == "portfolio":
		page.wait_for_selector('[data-testid="studio-portfolio-card"]', timeout=30000)
		page.wait_for_function("""() => (document.querySelector('[data-testid="studio-portfolio-summary"]') || {}).textContent.includes('tareas en')""", timeout=30000)
	elif state == "multi":
		page.locator('[data-testid="studio-joint-board-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-multi-task-card"]', timeout=30000)
	else:
		page.locator('[data-testid="studio-add-project-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-add-project-dialog"]', timeout=15000)
		page.wait_for_selector('[data-testid="studio-add-project-name"]', timeout=15000)
	page.wait_for_timeout(1000)


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
	"""Capture the nine Visual.csv R9-06 cases (portfolio/multi/alta x 3 sizes)."""
	cases: list[dict[str, Any]] = []
	outdir = runs_dir / run_label
	outdir.mkdir(parents=True, exist_ok=True)
	landmark_js = {"portfolio": CAND_PORTFOLIO_JS, "multi": CAND_MULTI_JS, "alta": CAND_ALTA_JS}
	for width, height in VIEWPORTS:
		context = browser.new_context(viewport={"width": width, "height": height}, locale="en-US",
		                              timezone_id="Europe/Madrid", color_scheme="light")
		context.add_init_script(
			"try { localStorage.setItem('hodei.studioNavigation', 'on');"
			" localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
		)
		for state in STATES:
			page = context.new_page()
			try:
				page.clock.set_fixed_time(FIXED_TIME_UTC)
			except Exception:
				pass
			page.goto(server.address + "/")
			page.wait_for_selector('[data-testid="studio-portfolio"]', timeout=30000)
			page.wait_for_timeout(900)
			_drive_candidate_state(page, state)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			cand_landmarks = page.evaluate(landmark_js[state])
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(state, proto_landmarks, width, height)
			subdir = "estados" if state == "alta" else "pantallas"
			reference = kit_root / "referencia" / subdir / f"{state}-{width}.png"
			box = region_box(state, width, height, proto_landmarks)
			pixels = region_compare312(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
			edges = edge_compare312(state, proto_landmarks, cand_landmarks, width)
			flats = flat_compare(reference, shot, flat_points(state, proto_landmarks, width, height))
			verdict = ("REQUIERE_REVISION"
			           if pixels.get("verdict") == "REQUIERE_REVISION" and edges["pass"] and flats["pass"]
			           else "DIFERENCIA")
			cases.append({
				"state": state, "width": width, "height": height,
				"reference": f"referencia/{subdir}/{state}-{width}.png",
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



def _cli_json(binary: Path, project_dir: Path, args: list[str]) -> tuple[int, Any, str]:
	code, out = run_cli(binary, project_dir, args)
	payload: Any = None
	try:
		payload = json.loads(out)
	except Exception:
		payload = None
	if isinstance(payload, dict) and isinstance(payload.get("task"), dict):
		payload = payload["task"]
	return code, payload, out


def _api_request(server: WsServer, method: str, path: str, payload: Any = None) -> tuple[int, Any]:
	data = json.dumps(payload).encode("utf-8") if payload is not None else None
	req = urllib.request.Request(
		server.address + path, data=data, method=method,
		headers={"Content-Type": "application/json", "Accept": "application/json"},
	)
	try:
		with urllib.request.urlopen(req, timeout=15) as response:
			return response.status, json.loads(response.read().decode("utf-8") or "{}")
	except urllib.error.HTTPError as exc:
		body = exc.read().decode("utf-8", errors="replace")
		try:
			return exc.code, json.loads(body or "{}")
		except Exception:
			return exc.code, {"raw": body[:300]}


def _new_context(browser: Any, studio: bool = True):
	context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
	                              timezone_id="Europe/Madrid", color_scheme="light")
	context.add_init_script(
		"try { localStorage.setItem('hodei.studioNavigation', '%s');"
		" localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
		% ("on" if studio else "false")
	)
	return context


def _wait_portfolio(page: Any) -> None:
	page.wait_for_selector('[data-testid="studio-portfolio-card"]', timeout=30000)
	page.wait_for_function(
		"""() => (document.querySelector('[data-testid="studio-portfolio-summary"]') || {}).textContent.includes('tareas en')""",
		timeout=30000,
	)


def _open_task_from_board(page: Any, title: str) -> str:
	page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
	card = page.locator('[data-testid="studio-task-card"]', has_text=title).first
	card.scroll_into_view_if_needed(timeout=15000)
	card.click(timeout=15000)
	try:
		page.wait_for_selector('[data-testid="studio-task-title"]', timeout=6000)
	except Exception:
		page.get_by_text(title, exact=True).first.click(timeout=15000)
		page.wait_for_selector('[data-testid="studio-task-title"]', timeout=20000)
	return str(page.locator('[data-testid="studio-task-title"]').input_value() or "")


def run_journeys(browser: Any, server: WsServer, binary: Path,
                 copy_root: Path, work_root: Path,
                 id_map: dict[str, Any]) -> tuple[dict[str, Any], WsServer]:
	"""Real journeys against the Rust server, CLI readback after writes."""
	dirs = {prefix: copy_root / id_map["projects"][prefix]["dir"] for prefix in ("HOD", "PK", "ND")}
	names = {prefix: id_map["projects"][prefix]["name"] for prefix in ("HOD", "PK", "ND")}
	ids = {prefix: prefix.lower() for prefix in ("HOD", "PK", "ND")}
	holder: dict[str, Any] = {"server": server}
	page_errors: list[str] = []
	results: dict[str, Any] = {}
	homonym_title = "Tarea homonima R906HOM"
	state: dict[str, Any] = {}

	def record(name: str, fn: Any) -> Any:
		try:
			detail = fn()
			results[name] = {"result": "PASS", **(detail or {})}
			return detail
		except Exception as exc:  # noqa: BLE001
			results[name] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}
			return None

	def journey_multi() -> dict[str, Any]:
		context = _new_context(browser)
		page = context.new_page()
		page.on("pageerror", lambda exc: page_errors.append(str(exc)[:200]))
		try:
			page.clock.set_fixed_time(FIXED_TIME_UTC)
		except Exception:
			pass
		page.goto(holder["server"].address + "/")
		_wait_portfolio(page)
		page.locator('[data-testid="studio-joint-board-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-multi-task-card"]', timeout=30000)
		page.wait_for_timeout(1000)
		count = page.locator('[data-testid="studio-multi-task-card"]').count()
		keys = {}
		for wanted in ("HOD-101", "PK-101", "ND-101"):
			loc = page.locator('[data-testid="studio-multi-task-card"][data-task-key="%s"]' % wanted).first
			keys[wanted] = bool(loc.is_visible()) and (wanted in (loc.locator('[data-testid="studio-multi-task-key"]').first.text_content() or ""))
		card = page.locator('[data-testid="studio-multi-task-card"][data-task-key="HOD-101"]').first
		card.locator('[data-testid="studio-multi-task-title"]').click(timeout=15000)
		page.wait_for_selector('[data-testid="studio-task-title"]', timeout=20000)
		sheet_title = str(page.locator('[data-testid="studio-task-title"]').input_value() or "")
		url = str(page.url)
		body_text = str(page.locator("body").text_content() or "")
		code, cli_payload, _out = _cli_json(binary, dirs["HOD"], ["task", "view", "HOD-101", "--json"])
		cli_title = str((cli_payload or {}).get("title") or "") if isinstance(cli_payload, dict) else ""
		ok = bool(count == 14 and all(keys.values()) and sheet_title == cli_title and cli_title
		          and "HOD-101" in url and "HOD-101" in body_text)
		if not ok:
			raise AssertionError(f"count={count} keys={keys} sheet={sheet_title!r} cli={cli_title!r} url={url}")
		detail = {"multi_card_count": count, "keys_visible": keys, "sheet_title": sheet_title,
		        "cli_title_hod101": cli_title, "url_after_open": url, "ui_full_key_visible": "HOD-101" in body_text}
		context.close()
		return detail

	def journey_homonyms() -> dict[str, Any]:
		created: dict[str, str] = {}
		for prefix in ("HOD", "PK", "ND"):
			code2, out2 = run_cli(binary, dirs[prefix], ["task", "create", homonym_title])
			tid = created_id(out2) if code2 == 0 else None
			if not tid:
				raise AssertionError(f"homonym create failed {prefix}: {out2.strip()[:200]}")
			created[prefix] = tid
		state["homonyms"] = dict(created)
		context = _new_context(browser)
		page = context.new_page()
		page.on("pageerror", lambda exc: page_errors.append(str(exc)[:200]))
		try:
			page.clock.set_fixed_time(FIXED_TIME_UTC)
		except Exception:
			pass
		detail_by_project: dict[str, Any] = {}
		for prefix in ("HOD", "PK", "ND"):
			project_id = ids[prefix]
			task_id = created[prefix]
			page.goto(holder["server"].address + "/")
			_wait_portfolio(page)
			page.locator('[data-testid="studio-portfolio-open"][data-project-id="%s"]' % project_id).click(timeout=15000)
			page.wait_for_url("**/projects/%s/board*" % project_id, timeout=30000)
			page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
			topbar = str(page.locator('[data-testid="studio-topbar"]').text_content() or "")
			sheet_title = _open_task_from_board(page, homonym_title)
			url = str(page.url)
			body_text = str(page.locator("body").text_content() or "")
			code, cli_payload, _out = _cli_json(binary, dirs[prefix], ["task", "view", task_id, "--json"])
			cli = cli_payload if isinstance(cli_payload, dict) else {}
			entry = {
				"project_id": project_id, "task_id": task_id, "url": url,
				"topbar_mentions_project": names[prefix] in topbar,
				"sheet_title": sheet_title,
				"ui_full_key_visible": task_id in body_text or task_id in url,
				"cli_id": cli.get("id"), "cli_title": cli.get("title"),
				"cli_status": cli.get("status"),
			}
			if not (entry["topbar_mentions_project"] and sheet_title == homonym_title
			        and cli.get("id") == task_id and cli.get("title") == homonym_title
			        and task_id in url):
				raise AssertionError(f"homonym {prefix} cotejo failed: {entry}")
			detail_by_project[prefix] = entry
			page.keyboard.press("Escape")
			page.wait_for_timeout(500)
		# Rail selector switch back to HOD from the ND board surface.
		page.goto(holder["server"].address + "/projects/nd/board")
		page.wait_for_selector('[data-testid="studio-project-select"]', timeout=30000)
		page.select_option('[data-testid="studio-project-select"]', value="hod", timeout=15000)
		page.wait_for_url("**/projects/hod/board*", timeout=30000)
		page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
		rail_url = str(page.url)
		context.close()
		return {"projects": detail_by_project, "rail_switch_to_hod_url": rail_url}

	def journey_alta() -> dict[str, Any]:
		lab_dir = copy_root / "project-lab"
		lab_dir.mkdir(parents=True, exist_ok=True)
		init_project(binary, lab_dir, "Laboratorio R9-06", "LAB")
		code, out = run_cli(binary, lab_dir, ["task", "create", "Raiz autorizada R906"])
		lab_task = created_id(out) if code == 0 else None
		if not lab_task:
			raise AssertionError(f"lab task create failed: {out.strip()[:200]}")
		state["lab_dir"] = str(lab_dir)
		state["lab_task"] = lab_task
		context = _new_context(browser)
		page = context.new_page()
		page.on("pageerror", lambda exc: page_errors.append(str(exc)[:200]))
		try:
			page.clock.set_fixed_time(FIXED_TIME_UTC)
		except Exception:
			pass
		page.goto(holder["server"].address + "/")
		_wait_portfolio(page)
		page.locator('[data-testid="studio-add-project-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-add-project-dialog"]', timeout=15000)
		page.fill('[data-testid="studio-add-project-name"]', "Laboratorio R9-06")
		page.fill('[data-testid="studio-add-project-prefix"]', "LAB")
		page.fill('[data-testid="studio-add-project-path"]', str(lab_dir))
		page.locator('[data-testid="studio-add-project-save"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-portfolio-notice"]', timeout=20000)
		notice = str(page.locator('[data-testid="studio-portfolio-notice"]').text_content() or "")
		page.wait_for_selector('[data-testid="studio-portfolio-card"][data-project-id="lab"]', timeout=20000)
		card_text = str(page.locator('[data-testid="studio-portfolio-card"][data-project-id="lab"]').text_content() or "")
		status, listing = _api_request(holder["server"], "GET", "/api/workspace")
		lab_entries = [e for e in (listing.get("projects") or []) if isinstance(e, dict) and e.get("id") == "lab"]
		manifest_text = (copy_root / "backlog-workspace.yml").read_text(encoding="utf-8")
		context.close()
		# Restart the server on the same copy: the alta must survive.
		holder["server"].stop()
		restarted = WsServer(binary, copy_root, work_root / "run1-server-restart.log", "/api/workspace")
		holder["server"] = restarted
		if not restarted.ready():
			raise AssertionError("restarted server did not become ready")
		context2 = _new_context(browser)
		page2 = context2.new_page()
		page2.on("pageerror", lambda exc: page_errors.append(str(exc)[:200]))
		try:
			page2.clock.set_fixed_time(FIXED_TIME_UTC)
		except Exception:
			pass
		page2.goto(restarted.address + "/")
		_wait_portfolio(page2)
		page2.wait_for_selector('[data-testid="studio-portfolio-card"][data-project-id="lab"]', timeout=30000)
		card_after = str(page2.locator('[data-testid="studio-portfolio-card"][data-project-id="lab"]').text_content() or "")
		served_after = "reinicia para abrirlo" not in card_after
		page2.locator('[data-testid="studio-portfolio-open"][data-project-id="lab"]').click(timeout=15000)
		page2.wait_for_url("**/projects/lab/board*", timeout=30000)
		page2.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
		context2.close()
		code, cli_payload, _out = _cli_json(binary, lab_dir, ["task", "view", lab_task, "--json"])
		cli = cli_payload if isinstance(cli_payload, dict) else {}
		ok = bool("lab" in notice.lower() and lab_entries and lab_entries[0].get("served") is False
		          and "lab:" in manifest_text and served_after
		          and cli.get("id") == lab_task and "Raiz autorizada" in str(cli.get("title") or ""))
		if not ok:
			raise AssertionError(f"alta cotejo failed notice={notice!r} entries={lab_entries} cli={cli}")
		return {
			"lab_dir": str(lab_dir), "lab_task": lab_task, "notice": notice,
			"card_before_restart": card_text.strip()[:160],
			"listing_before_restart": lab_entries,
			"manifest_contains_lab": "lab:" in manifest_text,
			"served_after_restart": served_after,
			"card_after_restart": card_after.strip()[:160],
			"cli_lab_task": cli,
		}

	def journey_duplicada() -> dict[str, Any]:
		lab_dir = Path(state.get("lab_dir") or (copy_root / "project-lab"))
		manifest = copy_root / "backlog-workspace.yml"
		before = hashlib_sha(manifest)
		_status, listing_before = _api_request(holder["server"], "GET", "/api/workspace")
		count_before = len(listing_before.get("projects") or [])
		context = _new_context(browser)
		page = context.new_page()
		page.on("pageerror", lambda exc: page_errors.append(str(exc)[:200]))
		try:
			page.clock.set_fixed_time(FIXED_TIME_UTC)
		except Exception:
			pass
		page.goto(holder["server"].address + "/")
		_wait_portfolio(page)
		page.locator('[data-testid="studio-add-project-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-add-project-dialog"]', timeout=15000)
		page.fill('[data-testid="studio-add-project-name"]', "Laboratorio R9-06")
		page.fill('[data-testid="studio-add-project-prefix"]', "LAB")
		page.fill('[data-testid="studio-add-project-path"]', str(lab_dir))
		page.locator('[data-testid="studio-add-project-save"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-add-project-error"]', timeout=20000)
		error_text = str(page.locator('[data-testid="studio-add-project-error"]').text_content() or "")
		dialog_open = bool(page.locator('[data-testid="studio-add-project-dialog"]').is_visible())
		page.keyboard.press("Escape")
		page.wait_for_timeout(600)
		context.close()
		after = hashlib_sha(manifest)
		_status, listing_after = _api_request(holder["server"], "GET", "/api/workspace")
		count_after = len(listing_after.get("projects") or [])
		ok = bool("PROJECT_DUPLICATE" in error_text and dialog_open and before == after and count_before == count_after)
		if not ok:
			raise AssertionError(f"duplicada failed error={error_text!r} dialog={dialog_open} manifest_same={before == after} counts={count_before}/{count_after}")
		return {"ui_error": error_text, "dialog_stayed_open": dialog_open,
		        "manifest_sha_before": before, "manifest_sha_after": after,
		        "listing_count_before": count_before, "listing_count_after": count_after}

	def journey_inaccesible() -> dict[str, Any]:
		pk_dir = dirs["PK"]
		off_dir = copy_root / (pk_dir.name + "-off")
		pk_dir.rename(off_dir)
		try:
			context = _new_context(browser)
			page = context.new_page()
			page.on("pageerror", lambda exc: page_errors.append(str(exc)[:200]))
			try:
				page.clock.set_fixed_time(FIXED_TIME_UTC)
			except Exception:
				pass
			page.goto(holder["server"].address + "/")
			_wait_portfolio(page)
			page.wait_for_timeout(1200)
			pk_card = page.locator('[data-testid="studio-portfolio-card"][data-project-id="pk"]')
			pk_error = ""
			try:
				pk_error = str(pk_card.locator('[data-testid="studio-portfolio-card-error"]').text_content(timeout=10000) or "")
			except Exception:
				pk_error = ""
			hod_open = page.locator('[data-testid="studio-portfolio-open"][data-project-id="hod"]').is_visible()
			nd_open = page.locator('[data-testid="studio-portfolio-open"][data-project-id="nd"]').is_visible()
			page.locator('[data-testid="studio-portfolio-open"][data-project-id="nd"]').click(timeout=15000)
			page.wait_for_url("**/projects/nd/board*", timeout=30000)
			page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
			context.close()
			code, cli_payload, _out = _cli_json(binary, dirs["HOD"], ["task", "view", "HOD-101", "--json"])
			cli_ok = isinstance(cli_payload, dict) and cli_payload.get("id") == "HOD-101"
			ok = bool(pk_error and hod_open and nd_open and cli_ok)
			if not ok:
				raise AssertionError(f"inaccesible failed pk_error={pk_error!r} hod={hod_open} nd={nd_open} cli={cli_ok}")
			return {"pk_error": pk_error, "hod_open_visible": hod_open, "nd_open_visible": nd_open,
			        "nd_board_opened": True, "cli_hod101_ok": bool(cli_ok)}
		finally:
			off_dir.rename(pk_dir)

	def journey_fuera() -> dict[str, Any]:
		evil_dir = work_root / "outside" / "project-evil"
		evil_dir.mkdir(parents=True, exist_ok=True)
		init_project(binary, evil_dir, "Fuera R9-06", "EVL")
		code, out = run_cli(binary, evil_dir, ["task", "create", "Fuera de ambito R906EVL"])
		evil_task = created_id(out) if code == 0 else None
		if not evil_task:
			raise AssertionError(f"evil create failed: {out.strip()[:200]}")
		state["evil_dir"] = str(evil_dir)
		state["evil_task"] = evil_task
		context = _new_context(browser)
		page = context.new_page()
		page.on("pageerror", lambda exc: page_errors.append(str(exc)[:200]))
		try:
			page.clock.set_fixed_time(FIXED_TIME_UTC)
		except Exception:
			pass
		page.goto(holder["server"].address + "/")
		_wait_portfolio(page)
		page.locator('[data-testid="studio-add-project-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-add-project-dialog"]', timeout=15000)
		page.fill('[data-testid="studio-add-project-name"]', "Fuera R9-06")
		page.fill('[data-testid="studio-add-project-prefix"]', "EVL")
		page.fill('[data-testid="studio-add-project-path"]', str(evil_dir))
		page.locator('[data-testid="studio-add-project-save"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-add-project-error"]', timeout=20000)
		error_text = str(page.locator('[data-testid="studio-add-project-error"]').text_content() or "")
		page.keyboard.press("Escape")
		page.wait_for_timeout(500)
		_status, listing = _api_request(holder["server"], "GET", "/api/workspace")
		listing_ids = [e.get("id") for e in (listing.get("projects") or []) if isinstance(e, dict)]
		# The rejected project tasks must appear in no board/search surface.
		page.goto(holder["server"].address + "/")
		_wait_portfolio(page)
		page.locator('[data-testid="studio-joint-board-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-multi-task-card"]', timeout=30000)
		page.wait_for_timeout(1000)
		multi_text = str(page.locator('[data-testid="studio-multi-lanes"]').text_content() or "")
		page.goto(holder["server"].address + "/projects/hod/board")
		page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
		page.keyboard.press("Control+K")
		try:
			page.wait_for_selector('[data-testid="global-search-input"]', timeout=4000)
			search_opened_via = "ctrl+k"
		except Exception:
			page.locator('[data-testid="studio-search-open"]').click(timeout=10000)
			page.wait_for_selector('[data-testid="global-search-input"]', timeout=15000)
			search_opened_via = "topbar-button-after-ctrl+k-timeout"
		page.fill('[data-testid="global-search-input"]', "Fuera de ambito R906EVL")
		page.wait_for_timeout(2200)
		options_texts = [str(x or "") for x in page.locator('.studio-search-panel [role="option"]').all_text_contents()]
		search_text = "\n".join(options_texts)
		context.close()
		code, cli_payload, _out = _cli_json(binary, evil_dir, ["task", "view", evil_task, "--json"])
		cli = cli_payload if isinstance(cli_payload, dict) else {}
		ok = bool("PROJECT_OUT_OF_SCOPE" in error_text and "evl" not in listing_ids
		         and "Fuera de ambito R906EVL" not in multi_text and evil_task not in multi_text
		         and "Fuera de ambito R906EVL" not in search_text
		         and cli.get("id") == evil_task)
		if not ok:
			raise AssertionError(f"fuera failed error={error_text!r} ids={listing_ids} cli={cli}")
		return {"ui_error": error_text, "listing_ids": listing_ids,
		        "evil_in_multi": "Fuera de ambito R906EVL" in multi_text,
		        "evil_in_search_options": "Fuera de ambito R906EVL" in search_text,
		        "search_options_count": len(options_texts),
		        "search_options_sample": options_texts[:4], "search_opened_via": search_opened_via,
		        "cli_evil_task": cli}

	def journey_fallback() -> dict[str, Any]:
		context = _new_context(browser, studio=False)
		page = context.new_page()
		page.on("pageerror", lambda exc: page_errors.append(str(exc)[:200]))
		try:
			page.clock.set_fixed_time(FIXED_TIME_UTC)
		except Exception:
			pass
		page.goto(holder["server"].address + "/")
		page.wait_for_selector("h1", timeout=30000)
		page.wait_for_timeout(1500)
		has_portfolio = page.locator('[data-testid="studio-portfolio"]').count() > 0
		h1_texts = [str(x or "").strip() for x in page.locator("h1").all_text_contents()]
		context.close()
		ok = bool(not has_portfolio and "Overview" in h1_texts)
		if not ok:
			raise AssertionError(f"fallback failed portfolio={has_portfolio} h1={h1_texts}")
		return {"studio_portfolio_present": has_portfolio, "h1_texts": h1_texts}

	record("multi_claves_y_apertura", journey_multi)
	record("alternar_tres_homonimas", journey_homonyms)
	record("alta_raiz_desde_ui_y_reinicio", journey_alta)
	record("alta_duplicada_rechazada", journey_duplicada)
	record("raiz_inaccesible_no_oculta_las_demas", journey_inaccesible)
	record("ruta_fuera_de_ambito_sin_mezclar", journey_fuera)
	record("fallback_clasico", journey_fallback)
	results["_state"] = state
	results["_page_errors"] = page_errors[:10]
	return results, holder["server"]


def hashlib_sha(path: Path) -> str:
	import hashlib as _hashlib
	return _hashlib.sha256(path.read_bytes()).hexdigest()


def api_checks(server: WsServer, binary: Path, copy_root: Path, state: dict[str, Any]) -> dict[str, Any]:
	"""Direct API negatives for the alta endpoint (HDB-313)."""
	lab_dir = state.get("lab_dir")
	evil_dir = state.get("evil_dir")
	out: dict[str, Any] = {}
	status, body = _api_request(server, "POST", "/api/workspace/projects", {"path": lab_dir} if lab_dir else {"path": "/nonexistent-r9-06"})
	out["duplicate_path"] = {"http_status": status, "code": body.get("code"), "error": body.get("error")}
	status, body = _api_request(server, "POST", "/api/workspace/projects", {"path": evil_dir} if evil_dir else {"path": "/tmp"})
	out["out_of_scope"] = {"http_status": status, "code": body.get("code"), "error": body.get("error")}
	status, body = _api_request(server, "POST", "/api/workspace/projects", {})
	out["missing_path"] = {"http_status": status, "code": body.get("code"), "error": body.get("error")}
	status, body = _api_request(server, "POST", "/api/workspace/projects", {"path": str(copy_root / "no-existe-r9-06")})
	out["not_found"] = {"http_status": status, "code": body.get("code"), "error": body.get("error")}
	# Security negatives (HDB-313 goldfish): every rejected shape must
	# write nothing; the manifest hash before/after proves it.
	manifest_path = copy_root / "backlog-workspace.yml"
	manifest_before = hashlib_sha(manifest_path)
	status, body = _api_request(server, "POST", "/api/workspace/projects", {"path": f"{copy_root}/../fuera-r9-06"})
	out["traversal_not_found"] = {"http_status": status, "code": body.get("code"), "error": body.get("error")}
	if evil_dir:
		status, body = _api_request(server, "POST", "/api/workspace/projects", {"path": f"{copy_root}/../outside/project-evil"})
		out["traversal_outside"] = {"http_status": status, "code": body.get("code"), "error": body.get("error")}
		link = copy_root / "link-fuera-r9-06"
		try:
			if link.exists() or link.is_symlink():
				link.unlink()
			link.symlink_to(evil_dir)
			status, body = _api_request(server, "POST", "/api/workspace/projects", {"path": str(link)})
			out["symlink_to_outside"] = {"http_status": status, "code": body.get("code"), "error": body.get("error")}
		finally:
			try:
				link.unlink()
			except Exception:
				pass
	status, body = _api_request(server, "POST", "/api/workspace/projects", {"path": str(copy_root)})
	out["workspace_root_itself"] = {"http_status": status, "code": body.get("code"), "error": body.get("error")}
	status, body = _api_request(server, "POST", "/api/workspace/projects", {"path": "../outside/project-evil"})
	out["relative_outside"] = {"http_status": status, "code": body.get("code"), "error": body.get("error")}
	status, body = _api_request(server, "POST", "/api/workspace/projects", {"path": "project-hod"})
	out["relative_duplicate"] = {"http_status": status, "code": body.get("code"), "error": body.get("error")}
	manifest_after = hashlib_sha(manifest_path)
	out["manifest_sha_before"] = manifest_before
	out["manifest_sha_after"] = manifest_after
	out["manifest_unchanged"] = bool(manifest_before == manifest_after)
	status, listing = _api_request(server, "GET", "/api/workspace")
	entries = [e for e in (listing.get("projects") or []) if isinstance(e, dict)]
	out["listing_ids"] = [e.get("id") for e in entries]
	out["lab_served"] = next((e.get("served") for e in entries if e.get("id") == "lab"), None)
	out["evl_absent"] = "evl" not in out["listing_ids"]
	return out


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	# Per-line strip: the first porcelain line loses its leading XY space to
	# git_text's trimming on some runs, which once produced a false breach.
	lines = [line.strip() for line in raw.splitlines() if "compat/evidence/hdb-313" not in line]
	return "\n".join(lines)


EXCEPTIONS = [
    "Regiones: portfolio/multi cortan el area de trabajo del prototipo (#workspace) bajo la cabecera Studio; la alta corta solo el panel lateral. El rail (R9-02) y la cabecera (R9-03) no entran y las secciones bajo las tarjetas de la cartera (dependencias y repositorios) quedan fuera de la region portfolio, aunque se renderizan con datos reales.",
    "Datos de semilla frente a laboratorio: repo y rama reales (directorio e init --no-git: sin rama) frente a Rubentxu/... y main del prototipo; Git Sin rama donde el prototipo dice Integrado; iteracion Ciclo 12 sin campo en WorkspaceProjectSummary ni en la configuracion (la tarjeta no la muestra; sub-slice hueco_iteracion medido: 456 px en los tres tamanos). En proyectos NUEVOS la ausencia es en parte autoinducida: el cajon recoge la iteracion activa y el servidor la descarta, ya anunciado en el aviso del propio cajon. Dependencias entre proyectos NOT_IMPORTED en la semilla de HDB-308 (la seccion se declara vacia en vez de simular filas).",
    "Tablero multiproyecto medido contra HDB-312 lote (mismo rasterizador, misma semilla; no analogia): Δ (313 multi menos 312 lote) a 1440x900: lane_heads 609-867=-258, hod101_hod102_cards 7423-1023=+6400, hod104_zone 3715-1705=+2010, hod105_card 3440-3980=-540, hod106_card 4367-4447=-80, other_cards 21668-113=+21555. A 1280x720: lane_heads -258, hod101_hod102 +6382, hod104_zone +2124, hod105 -346, hod106 +380, other_cards +11239. A 390x844: lane_heads 664-375=+289, hod101_hod102 +6236, hod104_zone/hod105/hod106 0-0=0, other_cards +2777. OJO: lane_heads no es comparable en definicion (312: lista de tres cabeceras; 313: solo el primer rect lane_head), asi que su delta no se interpreta. other_cards acotado POR TARJETA en 313 (1440: HOD-103 4144, HOD-104.1 3436, HOD-107 3296, HOD-108 3023, HOD-109 3071, ND-102 1906, PK-101 2792, ND-101/PK-102/HOD-116 0 por estar bajo el pliegue en ambos lados; 1280: HOD-103 2608, HOD-107 3301, HOD-108 3011, HOD-109 2319 y el resto 0; 390: solo HOD-103 2777). Atribucion solo de lo medido: faltan las pildoras Espera a ND-101 (HOD-101) y Espera a PK-101 (HOD-102) por dependencias entre proyectos NOT_IMPORTED, la pildora Revision de HOD-104 por propuesta no importada, y HOD-104.1 es una tarjeta solo-candidata en region (su equivalente HOD-116 del prototipo queda bajo el pliegue). El resto por tarjeta (p. ej. HOD-103/107/108/109/PK-101 con contenido coincidente en captura) queda como residual declarado sin causa: deriva de render de la tarjeta simplificada frente a la tarjeta de tablero de 311/312, no atribuido a dependencias.",
    "Alta: equipo, iteracion activa y definicion de cumplido viajan en el formulario del prototipo pero el servidor solo registra raiz, nombre y prefijo (el aviso del cajon lo declara); el proyecto registrado se lista al momento pero sus paginas se montan al reiniciar el servidor (restartRequired en la respuesta y aviso en la tarjeta).",
    "Controles sin operacion en el servidor local: Entrega informa del estado derivado sin simular una entrega; Flujo del tablero conjunto queda deshabilitado nombrado; Filtros/Vistas del tablero conjunto enlazan al tablero de cada proyecto, donde existen los cajones de HDB-312.",
    "Badges derivados: Boards Pendiente significa que quedan tareas abiertas (no terminadas) en el proyecto; Confirmado cuando no queda ninguna. Git Integrado solo con rama presente.",
]



def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB313 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB313 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB313 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb313-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-313",
		"alcance": "R9-06 conectar la cartera y el tablero conjunto Studio (tarjetas por proyecto, alta de raiz autorizada y tablero multiproyecto con claves visibles)",
		"metodo": {
			"regions": "portfolio/multi = prototype #workspace rect (main area below the Studio topbar: desktop x from rail edge, mobile full width from y=100) cut from measured prototype rects; alta = side panel x=[W-540,W) desktop / full viewport mobile (dimmed portfolio excluded)",
			"bands": "filtros: cabecera/campos/acciones; vistas: cabecera/guardar/lista; lote: cabecera/pestanas/resumen/contenido cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile",
			"flats": f"median RGB patches within +/-{FLAT_TOLERANCE} per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel in Playwright against the Rust workspace server: joint-board keys + open HOD-101 cotejado by CLI, homonym tasks created by CLI in HOD/PK/ND opened from each project scope with full key asserted in UI URL/body and CLI task view, authorized root added from the UI then server restarted and re-read, duplicate alta rejected, inaccessible root renamed away and restored, out-of-scope root rejected with its tasks absent from listing/multi/search, classic fallback without Studio",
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
	candidate_styles: dict[str, Any] = {}
	try:
		visual_rows, manifest = load_visual(kit_root)
		kit_check = verify_references(kit_root, manifest)
		manifest_doc = {
			"visual_rows": len(visual_rows),
			"unique_references": len(manifest),
			"r9_06_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-06"),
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
				spage.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
				spage.wait_for_timeout(900)
				candidate_styles = style_probe(
					spage, {k: v for k, v in CAND_STYLE_SELECTORS_311.items() if v}
				)
				styles_ctx.close()
				project_dir1 = copy1 / id_map["projects"]["HOD"]["dir"]
				journeys, server1 = run_journeys(browser, server1, Path(binary), copy1, work_root, id_map)
				negatives_api = api_checks(server1, Path(binary), copy1, journeys.get("_state") or {})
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
		if not all(d["ok"] for d in determinism) or len(determinism) != 9:
			integrity_failures.append(f"run1/run2 determinism diverged: {determinism}")
		receipt["visual"]["determinism"] = determinism
		receipt["visual"]["element_slices_run1"] = {
			f'{case["state"]}-{case["width"]}': case.get("element_slices")
			for case in run1_cases
		}
		receipt["journeys"] = journeys
		receipt["seed_cli"] = {"run1": {k: cli_run1.get(k) for k in ("checked", "mismatches") if k in cli_run1},
		                       "run2": {k: cli_run2.get(k) for k in ("checked", "mismatches") if k in cli_run2}}
		journey_failures = [name for name, entry in journeys.items()
		                    if name not in ("_page_errors", "_state") and entry.get("result") != "PASS"]
		if journey_failures:
			integrity_failures.append(f"journey failures: {journey_failures}")
		if journeys.get("_page_errors"):
			integrity_failures.append(f"page errors during journeys: {journeys['_page_errors']}")
		api_ok = bool(
			negatives_api.get("duplicate_path", {}).get("http_status") == 409
			and negatives_api.get("duplicate_path", {}).get("code") == "PROJECT_DUPLICATE_PATH"
			and negatives_api.get("out_of_scope", {}).get("http_status") == 403
			and negatives_api.get("out_of_scope", {}).get("code") == "PROJECT_OUT_OF_SCOPE"
			and negatives_api.get("missing_path", {}).get("http_status") == 400
			and negatives_api.get("not_found", {}).get("http_status") == 422
			and negatives_api.get("lab_served") is True
			and negatives_api.get("evl_absent")
			and negatives_api.get("traversal_outside", {}).get("http_status") == 403
			and negatives_api.get("traversal_outside", {}).get("code") == "PROJECT_OUT_OF_SCOPE"
			and negatives_api.get("symlink_to_outside", {}).get("http_status") == 403
			and negatives_api.get("symlink_to_outside", {}).get("code") == "PROJECT_OUT_OF_SCOPE"
			and negatives_api.get("workspace_root_itself", {}).get("http_status") == 403
			and negatives_api.get("workspace_root_itself", {}).get("code") == "PROJECT_OUT_OF_SCOPE"
			and negatives_api.get("relative_outside", {}).get("http_status") == 403
			and negatives_api.get("relative_outside", {}).get("code") == "PROJECT_OUT_OF_SCOPE"
			and negatives_api.get("relative_duplicate", {}).get("http_status") == 409
			and negatives_api.get("manifest_unchanged")
		)
		if negatives_api and not api_ok:
			integrity_failures.append(f"API negatives failed: {negatives_api}")
		receipt["negatives_api"] = negatives_api
		receipt["exceptions"] = EXCEPTIONS
		receipt["not_run"] = [
			"lector de pantalla real (sin SR en el entorno; evidencia de foco/teclado/ARIA en journeys)",
			"flujo conjunto (tab Flujo deshabilitado nombrado: sin motor de flujo multiproyecto en Rust)",
		]
		receipt["risks"] = [
			"El alta registra la raiz en el manifiesto backlog-workspace.yml del workspace; las rutas del proyecto nuevo se montan al reiniciar el servidor (restartRequired), no en caliente.",
			"El ambito autorizado del alta es el arbol bajo la carpeta del manifiesto: una raiz legitimamente fuera de ese arbol debe mover el manifiesto o el proyecto, no se relaja el control.",
			"Git/Boards de la tarjeta son estados derivados (rama y tareas abiertas), no el resultado de una operacion de entrega: el boton Entrega solo informa.",
			"Las dependencias entre proyectos de la semilla R9 no se importaron en HDB-308 (NOT_IMPORTED): la seccion de la cartera se muestra vacia con datos reales en vez de filas simuladas.",
		]
		product_pass = bool(
			counts_ok
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run1_cases)
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2_cases)
			and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
			and not journey_failures
			and api_ok
		)
		receipt["verdict"] = "PASS" if product_pass else "FAIL"
		receipt["verdict_detail"] = (
			"portfolio, multi-project board and add-project regions within R9-06 tolerances and journeys pass"
			if product_pass else
			"portfolio/multi/alta diverges from Studio or a journey failed; see visual cases, journeys and exceptions (element_slices decompose each region)"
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
		print(f"HDB313 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB313 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB313 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB313 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0



def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB313-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-313", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb313-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/filtros-1440.png"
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

		with tempfile.TemporaryDirectory(prefix="hdb313-region-") as tmp:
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
			ok_same = region_compare312(ref_p, same_p, (0, 0, 400, 200), "alta")
			ok_shift = region_compare312(ref_p, shifted_p, (0, 0, 400, 200), "alta")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			land = {"name": {"x": 20, "y": 20, "w": 40, "h": 20}}
			ok_sliced = region_compare312(ref_p, sliced_p, (0, 0, 400, 200), "alta", None, land, land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-nombre", groups.get("nombre", {}).get("pixels_over") == 800, str(groups.get("nombre", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB313-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB313-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB313-SELFTEST result: PASS")
	return 0



def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB313-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB313-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB313-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB313-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-05 filters, actor views and batches harness and receipt (HDB-313).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB313_KIT", "/tmp/muse-r9-hdb313")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-313")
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
