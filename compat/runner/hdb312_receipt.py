#!/usr/bin/env python3
"""R9-05 filters, actor views and visible batches harness and receipt (HDB-312).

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
from hdb308_seed import build_seed, created_id, run_cli  # noqa: E402
from hdb309_receipt import WsServer, inter_woff2_fingerprint, served_inter_fingerprint, style_probe  # noqa: E402
from hdb311_receipt import _pixel_box, _rect_delta, flat_compare  # noqa: E402
from hdb311_receipt import CANDIDATE_LANDMARKS_JS as CAND_LOTE_BASE_JS  # noqa: E402
from hdb311_receipt import CANDIDATE_STYLE_SELECTORS as CAND_STYLE_SELECTORS_311  # noqa: E402
from hdb311_receipt import PROTO_LANDMARKS_JS as PROTO_LOTE_BASE_JS  # noqa: E402
from hdb311_receipt import PROTOTYPE_STYLE_SELECTORS as PROTO_STYLE_SELECTORS_311  # noqa: E402
from hdb311_receipt import bands_from_landmarks as bands_from_landmarks311  # noqa: E402
from hdb311_receipt import flat_points as flat_points311  # noqa: E402
from hdb311_receipt import region_box as region_box311  # noqa: E402

STATES = ["filtros", "vistas", "lote"]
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
	if state == "lote":
		return region_box311(width, height)
	panel = proto.get("panel") or {}
	x0 = int(round(float(panel.get("x", width - PANEL_WIDTH))))
	return (x0, 0, width, height)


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
	if state == "lote":
		return bands_from_landmarks311(landmarks, width, height)
	head_bottom = _rect_bottom(landmarks, "head", 68)
	if state == "filtros":
		apply = landmarks.get("apply") or {}
		apply_top = int(round(float(apply["y"]))) if apply else head_bottom + 300
		return [
			("cabecera", 0, head_bottom),
			("campos", head_bottom, apply_top),
			("acciones", apply_top, height),
		]
	rule = landmarks.get("rule") or {}
	rule_y = int(round(float(rule["y"]))) if rule else head_bottom + 160
	return [
		("cabecera", 0, head_bottom),
		("guardar", head_bottom, rule_y),
		("lista", rule_y, height),
	]


def flat_points(state: str, landmarks: dict[str, Any], width: int,
                height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	if state == "lote":
		return flat_points311(landmarks, width)
	points: dict[str, tuple[float, float]] = {}
	panel = landmarks.get("panel")
	head = landmarks.get("head")
	if panel and head:
		points["panel_paper"] = (float(head["x"]) + float(head["w"]) - 120.0,
		                         float(head["y"]) + 6.0)
	text = landmarks.get("text") or landmarks.get("name_input")
	if text:
		points["field_paper"] = (float(text["x"]) + float(text["w"]) - 5.0,
		                         float(text["y"]) + float(text["h"]) / 2.0)
	button = landmarks.get("apply") or landmarks.get("save")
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
	if state == "filtros":
		groups = [
			("cabecera", _one(proto, "head") + _one(proto, "title") + _one(proto, "close"),
			 _one(cand, "head") + _one(cand, "title") + _one(cand, "close")),
			("texto", _one(proto, "text"), _one(cand, "text")),
			("responsable", _one(proto, "assignee"), _one(cand, "assignee")),
			("hito", _one(proto, "milestone"), _one(cand, "milestone")),
			("agrupar", _one(proto, "group"), _one(cand, "group")),
			("orden", _one(proto, "order"), _one(cand, "order")),
			("acciones", _one(proto, "apply") + _one(proto, "clear") + _one(proto, "density"),
			 _one(cand, "apply") + _one(cand, "clear") + _one(cand, "density")),
		]
	elif state == "vistas":
		groups = [
			("cabecera", _one(proto, "head") + _one(proto, "title") + _one(proto, "close"),
			 _one(cand, "head") + _one(cand, "title") + _one(cand, "close")),
			("guardar", _one(proto, "name_label") + _one(proto, "name_input") + _one(proto, "save"),
			 _one(cand, "name_label") + _one(cand, "name_input") + _one(cand, "save")),
			("lista", _one(proto, "rule") + list(proto.get("rows") or []),
			 _one(cand, "rule") + list(cand.get("rows") or [])),
		]
	else:
		proto_elem = proto.get("elements") or {}
		cand_elem = cand.get("elements") or {}
		proto_cards = proto_elem.get("cards") or {}
		cand_cards = cand_elem.get("cards") or {}
		named = ("HOD-101", "HOD-102", "HOD-104", "HOD-105", "HOD-106")

		def pair(tid: str) -> tuple[list[Any], list[Any]]:
			return _one(proto_cards, tid), _one(cand_cards, tid)

		proto_101_102, cand_101_102 = pair("HOD-101")[0] + pair("HOD-102")[0], pair("HOD-101")[1] + pair("HOD-102")[1]
		proto_104, cand_104 = pair("HOD-104")
		proto_105, cand_105 = pair("HOD-105")
		proto_106, cand_106 = pair("HOD-106")
		proto_other = [r for tid, r in proto_cards.items() if tid not in named and r]
		cand_other = [r for tid, r in cand_cards.items() if tid not in named and r]
		groups = [
			("pestanas", _one(proto, "filter_btn") + _one(proto, "views_btn"),
			 _one(cand, "filter_btn") + _one(cand, "views_btn")),
			("resumen", _one(proto, "summary_small") + _one(proto, "actions_btn")
			 + _one(proto, "deselect_btn") + _one(proto, "summary_button"),
			 _one(cand, "summary_small") + _one(cand, "actions_btn")
			 + _one(cand, "deselect_btn") + _one(cand, "summary_button")),
			("lane_heads", list(proto_elem.get("lane_heads") or []),
			 list(cand_elem.get("lane_heads") or [])),
			("hod101_hod102_cards", proto_101_102, cand_101_102),
			("hod104_zone", proto_104, cand_104),
			("hod105_card", proto_105, cand_105),
			("hod106_card", proto_106, cand_106),
			("other_cards", proto_other, cand_other),
			("gaps_entre_tarjetas", _card_gap_rects(proto_cards), _card_gap_rects(cand_cards)),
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
			"El resto no atribuido cae fuera de la union de rects prototipo/candidato "
			"de todos los grupos (incluidos los huecos entre tarjetas); su ubicacion "
			"se mide por columnas en remainder_by_column cuando es > 0."),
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
		"bands": band_stats,
		"element_slices": slices,
		"outlier_bbox": outlier,
	}


PROTO_FILTROS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const panel = document.querySelector('#panel');
  const btnByText = (t) => panel ? Array.from(panel.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith(t)) : null;
  return {
    panel: rect(panel),
    head: rect(document.querySelector('#modalhead')),
    title: rect(document.querySelector('#modalTitle')),
    close: rect(btnByText('Cerrar')),
    text: rect(document.querySelector('#fq')),
    assignee: rect(document.querySelector('#fo')),
    milestone: rect(document.querySelector('#fm')),
    group: rect(document.querySelector('#fg')),
    order: rect(document.querySelector('#fs')),
    apply: rect(btnByText('Aplicar')),
    clear: rect(btnByText('Limpiar')),
    density: rect(btnByText('Alternar densidad')),
  };
}
"""

PROTO_VISTAS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const panel = document.querySelector('#panel');
  const btnByText = (t) => panel ? Array.from(panel.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith(t)) : null;
  const body = document.querySelector('#modalbody');
  const rows = body ? Array.from(body.querySelectorAll('.row')).filter(r => r.querySelector('button')) : [];
  return {
    panel: rect(panel),
    head: rect(document.querySelector('#modalhead')),
    title: rect(document.querySelector('#modalTitle')),
    close: rect(btnByText('Cerrar')),
    name_label: rect(body ? body.querySelector('label.field') : null),
    name_input: rect(document.querySelector('#vname')),
    save: rect(btnByText('Guardar vista')),
    rule: rect(body ? body.querySelector('hr') : null),
    rows: rows.map(r => rect(r)),
  };
}
"""

CAND_FILTROS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const panel = byId('studio-organize-filters-dialog');
  return {
    panel: rect(panel),
    head: rect(panel ? panel.querySelector(':scope > div:first-child') : null),
    title: rect(panel ? panel.querySelector('h2') : null),
    close: rect(panel ? Array.from(panel.querySelectorAll('button')).find(b => b.getAttribute('aria-label') === 'Cerrar') : null),
    text: rect(byId('studio-filter-text')),
    assignee: rect(byId('studio-filter-assignee')),
    milestone: rect(byId('studio-filter-milestone')),
    group: rect(byId('studio-filter-group')),
    order: rect(byId('studio-filter-order')),
    apply: rect(byId('studio-filter-apply')),
    clear: rect(byId('studio-filter-clear')),
    density: rect(byId('studio-filter-density')),
  };
}
"""

CAND_VISTAS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const panel = byId('studio-organize-views-dialog');
  const body = panel ? panel.querySelector(':scope > div:last-child') : null;
  return {
    panel: rect(panel),
    head: rect(panel ? panel.querySelector(':scope > div:first-child') : null),
    title: rect(panel ? panel.querySelector('h2') : null),
    close: rect(panel ? Array.from(panel.querySelectorAll('button')).find(b => b.getAttribute('aria-label') === 'Cerrar') : null),
    name_label: rect(panel ? panel.querySelector('.studio-organize-field') : null),
    name_input: rect(byId('studio-view-name')),
    save: rect(byId('studio-view-save')),
    rule: rect(panel ? panel.querySelector('.studio-organize-rule') : null),
    rows: body ? Array.from(body.querySelectorAll('.studio-organize-viewrow')).map(r => rect(r)) : [],
  };
}
"""

PROTO_LOTE_JS = r"""
() => {
  const base = (%s)();
  const byText = (t) => Array.from(document.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith(t) && b.getBoundingClientRect().width > 0);
  return {
    ...base,
    actions_btn: rectOf(byText('Acciones')),
    deselect_btn: rectOf(byText('Deseleccionar')),
    filter_btn: rectOf(byText('Filtros')),
    views_btn: rectOf(byText('Vistas')),
  };
  function rectOf(el) { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; }
}
""" % PROTO_LOTE_BASE_JS.strip()

CAND_LOTE_JS = r"""
() => {
  const base = (%s)();
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const byText = (t) => Array.from(document.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith(t) && b.getBoundingClientRect().width > 0);
  return {
    ...base,
    actions_btn: rectOf(byText('Acciones')),
    deselect_btn: rectOf(byText('Deseleccionar')),
    filter_btn: rectOf(byId('task-filter-open')),
    views_btn: rectOf(byId('studio-views-open')),
  };
  function rectOf(el) { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; }
}
""" % CAND_LOTE_BASE_JS.strip()


def edge_compare312(state: str, proto: dict[str, Any], cand: dict[str, Any],
                    width: int) -> dict[str, Any]:
	tol = edge_tolerance(width)
	if state == "filtros":
		keys = ("panel", "head", "title", "close", "text", "assignee", "milestone",
		        "group", "order", "apply", "clear", "density")
	elif state == "vistas":
		keys = ("panel", "head", "title", "close", "name_label", "name_input", "save", "rule")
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
	"""Render the kit prototype drawers/selection: landmarks, styles, raster check."""
	html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
	outdir = workdir / "proto-local"
	outdir.mkdir(parents=True, exist_ok=True)
	landmarks: dict[str, Any] = {}
	screenshots: dict[str, Path] = {}
	styles: dict[str, Any] = {}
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
		if width == 1440:
			selectors = {k: v for k, v in PROTO_STYLE_SELECTORS_311.items() if v}
			styles = style_probe(page, selectors)
		page.evaluate("filterPanel()")
		page.wait_for_selector("#fq", timeout=10000)
		page.wait_for_timeout(600)
		page.evaluate("document.fonts.ready")
		landmarks[f"filtros-{width}"] = page.evaluate(PROTO_FILTROS_JS)
		shot = outdir / f"filtros-{width}.png"
		page.screenshot(path=str(shot), animations="disabled")
		screenshots[f"filtros-{width}"] = shot
		page.evaluate("closePanel()")
		page.wait_for_timeout(400)
		page.evaluate("savedViews()")
		page.wait_for_selector("#vname", timeout=10000)
		page.wait_for_timeout(600)
		page.evaluate("document.fonts.ready")
		landmarks[f"vistas-{width}"] = page.evaluate(PROTO_VISTAS_JS)
		shot2 = outdir / f"vistas-{width}.png"
		page.screenshot(path=str(shot2), animations="disabled")
		screenshots[f"vistas-{width}"] = shot2
		page.evaluate("closePanel()")
		page.wait_for_timeout(400)
		page.get_by_role("button", name="Seleccionar visibles").first.click(timeout=10000)
		page.wait_for_function("""() => Array.from(document.querySelectorAll('button'))
		  .some(b => (b.textContent || '').includes('Acciones'))""", timeout=10000)
		page.wait_for_timeout(700)
		page.evaluate("document.fonts.ready")
		landmarks[f"lote-{width}"] = page.evaluate(PROTO_LOTE_JS)
		shot3 = outdir / f"lote-{width}.png"
		page.screenshot(path=str(shot3), animations="disabled")
		screenshots[f"lote-{width}"] = shot3
		page.close()
	same_rasterizer: dict[str, Any] = {}
	for key, shot in screenshots.items():
		state, width_s = key.rsplit("-", 1)
		width = int(width_s)
		height = 900 if width == 1440 else 720 if width == 1280 else 844
		box = region_box(state, width, height, landmarks[key])
		reference = kit_root / "referencia" / "pantallas" / f"{key}.png"
		cmp_result = region_compare312(reference, shot, box, state)
		same_rasterizer[key] = {
			"pct_over_threshold": cmp_result.get("pct_over_threshold"),
			"pixels_over": cmp_result.get("pixels_over"),
			"region_pixels": cmp_result.get("region_pixels"),
			"region_box": list(box),
		}
	return {"landmarks": landmarks, "screenshots": screenshots,
	        "styles_board_1440": styles, "same_rasterizer": same_rasterizer}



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
		if key in ("search", "undo", "redo", "theme", "settings", "menu", "close", "input", "text", "assignee", "milestone", "group", "order", "apply", "clear", "density", "name_label", "name_input", "save", "actions_btn", "deselect_btn", "filter_btn", "views_btn")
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


def _open_candidate_drawer(page: Any, state: str) -> None:
	if state == "filtros":
		page.locator('[data-testid="task-filter-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', timeout=15000)
		page.wait_for_selector('[data-testid="studio-filter-text"]', timeout=15000)
	elif state == "vistas":
		page.locator('[data-testid="studio-views-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-organize-views-dialog"]', timeout=15000)
		page.wait_for_selector('[data-testid="studio-view-name"]', timeout=15000)
		try:
			page.wait_for_selector('[data-testid="studio-view-loading"]', state="detached", timeout=10000)
		except Exception:
			pass
	else:
		page.locator("button", has_text="Seleccionar visibles").first.click(timeout=10000)
		page.wait_for_function("""() => Array.from(document.querySelectorAll('button'))
		  .some(b => (b.textContent || '').includes('Acciones'))""", timeout=15000)
	page.wait_for_timeout(800)


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
	"""Capture the nine Visual.csv R9-05 cases (filtros/vistas/lote x 3 sizes)."""
	cases: list[dict[str, Any]] = []
	outdir = runs_dir / run_label
	outdir.mkdir(parents=True, exist_ok=True)
	landmark_js = {"filtros": CAND_FILTROS_JS, "vistas": CAND_VISTAS_JS, "lote": CAND_LOTE_JS}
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
			page.goto(server.address + "/projects/hod/board")
			page.wait_for_selector('[data-testid="studio-topbar"]', timeout=30000)
			page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
			page.wait_for_timeout(1100)
			_open_candidate_drawer(page, state)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			cand_landmarks = page.evaluate(landmark_js[state])
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(state, proto_landmarks, width, height)
			reference = kit_root / "referencia" / "pantallas" / f"{state}-{width}.png"
			box = region_box(state, width, height, proto_landmarks)
			pixels = region_compare312(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
			edges = edge_compare312(state, proto_landmarks, cand_landmarks, width)
			flats = flat_compare(reference, shot, flat_points(state, proto_landmarks, width, height))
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



def _dom_visible_ids(page: Any) -> list[str]:
	"""Board card IDs in DOM order, read from the rendered cards."""
	raw = page.evaluate("""() => Array.from(document.querySelectorAll('[data-testid="studio-task-card"]'))
	  .map(c => Array.from(c.querySelectorAll('small')).map(s => (s.textContent || '').trim())
	    .find(t => /^[A-Z]{2,10}-\\d+(\\.\\d+)*$/.test(t)) || '')""")
	return [item for item in raw if item]


def _summary_text(page: Any) -> str:
	return " ".join((page.locator(".studio-board-summary-row").first.text_content() or "").split())


def _cli_json(binary: Path, project_dir: Path, args: list[str]) -> tuple[int, Any, str]:
	code, out = run_cli(binary, project_dir, args)
	payload: Any = None
	start = out.find("{")
	if start >= 0:
		try:
			payload = json.loads(out[start:])
		except Exception:
			payload = None
	return code, payload, out


def _cli_list(binary: Path, project_dir: Path, extra: list[str]) -> list[dict[str, Any]]:
	code, payload, out = _cli_json(binary, project_dir, ["task", "list", "--json", *extra])
	assert code == 0 and isinstance(payload, dict), f"task list {extra} failed: {out[:300]}"
	return list(payload.get("tasks") or [])


def _goto_clean_board(page: Any, server: WsServer) -> None:
	page.goto(server.address + "/projects/hod/board")
	page.wait_for_selector('[data-testid="studio-topbar"]', timeout=30000)
	page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
	page.wait_for_timeout(1000)


def _open_filters(page: Any) -> None:
	page.locator('[data-testid="task-filter-open"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', timeout=15000)
	page.wait_for_timeout(500)


def _close_drawer(page: Any) -> None:
	if page.locator('[data-testid^="studio-organize-"][data-testid$="-dialog"]').count() > 0:
		page.keyboard.press("Escape")
		page.wait_for_timeout(500)


def _wait_card_count(page: Any, count: int) -> None:
	page.wait_for_function(
		"""(n) => document.querySelectorAll('[data-testid="studio-task-card"]').length === n""",
		arg=count, timeout=15000)
	page.wait_for_timeout(400)


def _journey_filtros(page: Any, server: WsServer, binary: Path, project_dir: Path) -> dict[str, Any]:
	"""AC1: draft filters apply on demand; IDs cotejados con CLI."""
	_goto_clean_board(page, server)
	all_ids = _dom_visible_ids(page)
	assert len(all_ids) >= 3, all_ids
	ilargia_cli = _cli_list(binary, project_dir, ["--assignee", ACTOR, "--sort", "id"])
	ilargia_ids = [str(task["id"]) for task in ilargia_cli]
	assert ilargia_ids, "seed without Ilargia tasks"
	_open_filters(page)
	page.locator('[data-testid="studio-filter-assignee"]').select_option(ACTOR, timeout=10000)
	page.wait_for_timeout(400)
	draft_ids = _dom_visible_ids(page)
	assert draft_ids == all_ids, f"draft leaked into the board: {draft_ids} vs {all_ids}"
	page.locator('[data-testid="studio-filter-apply"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', state="detached", timeout=15000)
	_wait_card_count(page, len(ilargia_ids))
	filtered_ids = _dom_visible_ids(page)
	assert set(filtered_ids) == set(ilargia_ids), f"board {filtered_ids} != CLI assignee {ilargia_ids}"
	url_now = page.url
	assert "assignee=" in url_now, url_now
	# Limpiar restablece los campos del cajon y la seleccion.
	page.locator("button", has_text="Seleccionar visibles").first.click(timeout=10000)
	page.wait_for_timeout(500)
	assert "Acciones" in _summary_text(page), _summary_text(page)
	_open_filters(page)
	page.locator('[data-testid="studio-filter-clear"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', state="detached", timeout=15000)
	_wait_card_count(page, len(all_ids))
	restored_ids = _dom_visible_ids(page)
	summary_after = _summary_text(page)
	assert set(restored_ids) == set(all_ids), (restored_ids, all_ids)
	assert "Acciones" not in summary_after, summary_after
	# Text filter alone through the same drawer, cotejado con CLI search.
	_open_filters(page)
	page.locator('[data-testid="studio-filter-text"]').fill("expediente")
	page.locator('[data-testid="studio-filter-apply"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(1000)
	text_ids = _dom_visible_ids(page)
	cli_search = _cli_list(binary, project_dir, ["--search", "expediente"])
	cli_search_ids = [str(task["id"]) for task in cli_search]
	assert text_ids, "text filter matched nothing on the board"
	assert text_ids == cli_search_ids, (text_ids, cli_search_ids)
	_open_filters(page)
	page.locator('[data-testid="studio-filter-clear"]').click(timeout=10000)
	page.wait_for_timeout(900)
	return {
		"all_visible_count": len(all_ids),
		"cli_assignee_ids_sorted": sorted(ilargia_ids),
		"board_ids_after_apply": filtered_ids,
		"board_ids_set_equals_cli": set(filtered_ids) == set(ilargia_ids),
		"url_after_apply": url_now,
		"text_ids": text_ids,
		"text_ids_equal_cli_exact_order": text_ids == cli_search_ids,
		"cli_search_expediente_ids": cli_search_ids,
		"ids_after_limpiar_count": len(restored_ids),
		"summary_after_limpiar": summary_after,
	}
def _open_views(page: Any) -> None:
	page.locator('[data-testid="studio-views-open"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-views-dialog"]', timeout=15000)
	page.wait_for_selector('[data-testid="studio-view-name"]', timeout=15000)
	page.wait_for_timeout(600)


def _journey_vistas(page: Any, server: WsServer, binary: Path,
                    project_dir: Path) -> dict[str, Any]:
	"""AC2: guardar una consulta, reabrirla y cotejar IDs y orden (API + CLI)."""
	_goto_clean_board(page, server)
	all_board_ids = _dom_visible_ids(page)
	_open_filters(page)
	page.locator('[data-testid="studio-filter-assignee"]').select_option(ACTOR, timeout=10000)
	page.locator('[data-testid="studio-filter-apply"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(900)
	board_order_before_save = _dom_visible_ids(page)
	_open_views(page)
	page.locator('[data-testid="studio-view-name"]').fill(VIEW_NAME)
	page.locator('[data-testid="studio-view-save"]').click(timeout=10000)
	page.wait_for_function(
		"""(name) => Array.from(document.querySelectorAll('[data-testid="studio-view-load"]'))
		  .some(b => (b.textContent || '').includes(name))""",
		arg=VIEW_NAME, timeout=15000)
	page.wait_for_timeout(600)
	# Discovery of the saved id through the public list endpoint.
	with urllib.request.urlopen(server.address + "/projects/hod/api/work/saved-queries", timeout=20) as resp:
		listed = json.loads(resp.read().decode("utf-8")).get("savedQueries") or []
	mine = [q for q in listed if q.get("title") == VIEW_NAME]
	assert len(mine) == 1, listed
	view_id = str(mine[0]["id"])
	owner = str(mine[0].get("owner") or "")
	assert owner.strip().lower() == ACTOR.lower(), mine
	# Server execution (API) and CLI execution must agree in IDs and order.
	with urllib.request.urlopen(
			server.address + f"/projects/hod/api/work/saved-queries/{view_id}/execute?actor={ACTOR}",
			timeout=20) as resp:
		execution = json.loads(resp.read().decode("utf-8"))
	api_ids = [str(item["taskId"]) for item in execution.get("items") or []]
	code, cli_exec_payload, cli_exec_out = _cli_json(
		binary, project_dir, ["work", "saved-queries", "execute", view_id, "--actor", ACTOR, "--json"])
	assert code == 0 and isinstance(cli_exec_payload, dict), cli_exec_out[:300]
	cli_exec_ids = [str(item["taskId"]) for item in cli_exec_payload.get("items") or []]
	cli_list_ids = [str(task["id"]) for task in _cli_list(
		binary, project_dir, ["--assignee", ACTOR, "--sort", "id"])]
	assert api_ids == cli_exec_ids, (api_ids, cli_exec_ids)
	assert api_ids == cli_list_ids, (api_ids, cli_list_ids)
	assert api_ids == sorted(api_ids), api_ids
	# Limpiar y reabrir desde el cajon: el tablero vuelve a esas IDs.
	page.keyboard.press("Escape")
	page.wait_for_selector('[data-testid="studio-organize-views-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(500)
	_open_filters(page)
	page.locator('[data-testid="studio-filter-clear"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(900)
	board_after_clear = _dom_visible_ids(page)
	assert set(board_after_clear) == set(all_board_ids), (board_after_clear, all_board_ids)
	assert set(api_ids) <= set(board_after_clear), (api_ids, board_after_clear)
	_open_views(page)
	page.locator('[data-testid="studio-view-load"]', has_text=VIEW_NAME).first.click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-views-dialog"]', state="detached", timeout=15000)
	_wait_card_count(page, len(api_ids))
	board_ids = _dom_visible_ids(page)
	assert set(board_ids) == set(api_ids), (board_ids, api_ids)
	assert board_ids == board_order_before_save, (board_ids, board_order_before_save)
	url_after = page.url
	assert "assignee=" in url_after, url_after
	return {
		"view_id": view_id,
		"view_owner": owner,
		"api_execution_ids": api_ids,
		"cli_execution_ids": cli_exec_ids,
		"cli_list_assignee_sorted_ids": cli_list_ids,
		"cli_execution_stdout_head": cli_exec_out.strip()[:600],
		"board_ids_after_reopen": board_ids,
		"board_order_before_save": board_order_before_save,
		"board_order_after_reopen_equal": board_ids == board_order_before_save,
		"url_after_reopen": url_after,
		"scope_matches": bool(execution.get("scopeMatches")),
	}


def _journey_actor_views(page: Any, server: WsServer) -> dict[str, Any]:
	"""AC1 vistas por actor: la vista de Ilargia no aparece con Ane."""
	_goto_clean_board(page, server)
	select = page.locator('[data-testid="studio-actor-select"]')
	assert select.count() == 1
	select.select_option(label="Ane", timeout=10000)
	page.wait_for_timeout(800)
	_open_views(page)
	rows_ane = page.locator('[data-testid="studio-view-load"]').all_text_contents()
	assert all(VIEW_NAME not in row for row in rows_ane), rows_ane
	page.keyboard.press("Escape")
	page.wait_for_selector('[data-testid="studio-organize-views-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(500)
	select.select_option(label=ACTOR, timeout=10000)
	page.wait_for_timeout(800)
	_open_views(page)
	rows_ilargia = page.locator('[data-testid="studio-view-load"]').all_text_contents()
	assert any(VIEW_NAME in row for row in rows_ilargia), rows_ilargia
	page.keyboard.press("Escape")
	page.wait_for_timeout(500)
	return {
		"rows_with_ane": [row.strip() for row in rows_ane],
		"rows_back_with_ilargia": [row.strip() for row in rows_ilargia],
	}
def _cli_create(binary: Path, project_dir: Path, title: str, assignee: str) -> str:
	args = ["task", "create", title] + (["--assignee", assignee] if assignee else [])
	code, out = run_cli(binary, project_dir, args)
	assert code == 0, f"task create failed: {out[:300]}"
	task_id = created_id(out)
	assert task_id, f"no created id in CLI output: {out[:300]}"
	return task_id


def _api_task_revisions(server: WsServer) -> dict[str, str]:
	with urllib.request.urlopen(server.address + "/projects/hod/api/tasks", timeout=20) as resp:
		data = json.loads(resp.read().decode("utf-8"))
	tasks = data if isinstance(data, list) else (data.get("tasks") or [])
	return {str(task["id"]): str(task.get("revision") or "") for task in tasks if isinstance(task, dict) and task.get("id")}


def _pick_unique_token(binary: Path, project_dir: Path,
                       visible_tasks: list[dict[str, Any]], visible_ids: list[str]) -> str:
	import re as _re

	words: list[str] = []
	for task in visible_tasks:
		for word in _re.findall(r"[A-Za-zÁÉÍÓÚáéíóú]{5,}", str(task.get("title") or "").lower()):
			if word not in words:
				words.append(word)
	for word in words:
		hits = [tid for tid in visible_ids
		        if tid in {str(t["id"]) for t in _cli_list(binary, project_dir, ["--search", word])}]
		if len(hits) == 1:
			return word
	raise AssertionError(f"no CLI-unique token across visible titles: {[str(t.get('title')) for t in visible_tasks]}")


def _journey_lote_ocultas(page: Any, server: WsServer, binary: Path,
                          project_dir: Path) -> dict[str, Any]:
	"""AC2/AC3: ocultar parte de la seleccion y confirmar un lote visible."""
	_goto_clean_board(page, server)
	_open_filters(page)
	page.locator('[data-testid="studio-filter-assignee"]').select_option(ACTOR, timeout=10000)
	page.locator('[data-testid="studio-filter-apply"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(900)
	visible_ids = _dom_visible_ids(page)
	assert len(visible_ids) >= 2, visible_ids
	cli_before = {str(t["id"]): t for t in _cli_list(binary, project_dir, ["--assignee", ACTOR])}
	visible_tasks = [cli_before[tid] for tid in visible_ids if tid in cli_before]
	token = _pick_unique_token(binary, project_dir, visible_tasks, visible_ids)
	page.locator("button", has_text="Seleccionar visibles").first.click(timeout=10000)
	page.wait_for_timeout(600)
	assert f"Acciones · {len(visible_ids)}" in _summary_text(page), _summary_text(page)
	_open_filters(page)
	page.locator('[data-testid="studio-filter-text"]').fill(token)
	page.locator('[data-testid="studio-filter-apply"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(900)
	subset_ids = _dom_visible_ids(page)
	hidden_ids = [tid for tid in visible_ids if tid not in subset_ids]
	assert subset_ids and hidden_ids, (subset_ids, hidden_ids)
	assert f"Acciones · {len(visible_ids)}" in _summary_text(page), _summary_text(page)
	statuses_seen: list[str] = []
	for task in _cli_list(binary, project_dir, []):
		if str(task["status"]) not in statuses_seen:
			statuses_seen.append(str(task["status"]))
	hidden_detail_before = {
		tid: {
			"title": cli_task_view(binary, project_dir, tid).get("title"),
			"status": str(cli_before[tid].get("status")),
			"revision": _api_task_revisions(server).get(tid),
		}
		for tid in hidden_ids
	}
	target = next(s for s in statuses_seen if s != str(cli_before[subset_ids[0]].get("status")))
	page.locator("button", has_text="Acciones").first.click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-batch-dialog"]', timeout=15000)
	page.wait_for_timeout(600)
	dialog_text = page.locator('[data-testid="studio-organize-batch-dialog"]').inner_text(timeout=10000)
	assert f"{len(subset_ids)} visibles" in dialog_text, dialog_text
	assert f"{len(hidden_ids)} ocultas excluidas" in dialog_text, dialog_text
	for tid in subset_ids:
		assert tid in dialog_text, dialog_text
	for tid in hidden_ids:
		assert tid not in dialog_text, dialog_text
	page.locator('[data-testid="studio-batch-status"]').select_option(target, timeout=10000)
	page.locator('[data-testid="studio-batch-apply"]').click(timeout=10000)
	page.wait_for_timeout(500)
	confirm_text = page.locator('[data-testid="studio-batch-confirm-summary"]').inner_text(timeout=10000)
	assert ", ".join(subset_ids) in confirm_text and target in confirm_text, confirm_text
	page.locator('[data-testid="studio-batch-confirm"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-batch-results"]', timeout=20000)
	page.wait_for_timeout(800)
	results_text = page.locator('[data-testid="studio-batch-results"]').inner_text(timeout=10000)
	assert "Rechazado" not in results_text, results_text
	page.locator('[data-testid="studio-batch-close"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-batch-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(600)
	cli_after = {str(t["id"]): t for t in _cli_list(binary, project_dir, [])}
	for tid in subset_ids:
		assert str(cli_after[tid].get("status")) == target, (tid, cli_after[tid])
	for tid in hidden_ids:
		assert str(cli_after[tid].get("status")) == str(cli_before[tid].get("status")), (tid, cli_after[tid], cli_before[tid])
	hidden_detail_after = {
		tid: {
			"title": cli_task_view(binary, project_dir, tid).get("title"),
			"status": str(cli_after[tid].get("status")),
			"revision": _api_task_revisions(server).get(tid),
		}
		for tid in hidden_ids
	}
	assert hidden_detail_after == hidden_detail_before, (hidden_detail_after, hidden_detail_before)
	remaining = _summary_text(page)
	assert f"Acciones · {len(hidden_ids)}" in remaining, remaining
	return {
		"token": token,
		"visible_before": visible_ids,
		"subset_applied": subset_ids,
		"hidden_untouched": hidden_ids,
		"target_status": target,
		"hidden_detail_before": hidden_detail_before,
		"hidden_detail_after": hidden_detail_after,
		"hidden_status_before": {tid: str(cli_before[tid].get("status")) for tid in hidden_ids},
		"hidden_status_after": {tid: str(cli_after[tid].get("status")) for tid in hidden_ids},
		"subset_status_after": {tid: str(cli_after[tid].get("status")) for tid in subset_ids},
		"confirm_summary": confirm_text.strip(),
		"summary_after": remaining,
	}
def _journey_lote_parcial(page: Any, server: WsServer, binary: Path,
                           project_dir: Path) -> dict[str, Any]:
	"""AC3: rechazo parcial conserva seleccion y motivo; reintento solo fallidas."""
	_goto_clean_board(page, server)
	ids = [
		_cli_create(binary, project_dir, "Lote parcial R9-05 Uno", ACTOR),
		_cli_create(binary, project_dir, "Lote parcial R9-05 Dos", ACTOR),
		_cli_create(binary, project_dir, "Lote parcial R9-05 Tres", ACTOR),
	]
	_goto_clean_board(page, server)
	_open_filters(page)
	page.locator('[data-testid="studio-filter-text"]').fill("Lote parcial")
	page.locator('[data-testid="studio-filter-apply"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', state="detached", timeout=15000)
	_wait_card_count(page, 3)
	assert set(_dom_visible_ids(page)) == set(ids), (_dom_visible_ids(page), ids)
	page.locator("button", has_text="Seleccionar visibles").first.click(timeout=10000)
	page.wait_for_timeout(600)
	page.locator("button", has_text="Acciones").first.click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-batch-dialog"]', timeout=15000)
	page.wait_for_timeout(500)
	page.locator('[data-testid="studio-batch-assignee"]').select_option("Mikel", timeout=10000)
	page.locator('[data-testid="studio-batch-apply"]').click(timeout=10000)
	page.wait_for_timeout(500)
	confirm_text = page.locator('[data-testid="studio-batch-confirm-summary"]').inner_text(timeout=10000)
	assert all(tid in confirm_text for tid in ids) and "Mikel" in confirm_text, confirm_text
	failed_id = ids[1]
	code, out = run_cli(binary, project_dir, ["task", "edit", failed_id, "--title", "Lote parcial R9-05 Dos editado"])
	assert code == 0, out[:300]
	page.locator('[data-testid="studio-batch-confirm"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-batch-results"]', timeout=30000)
	page.wait_for_timeout(1000)
	results_text = page.locator('[data-testid="studio-batch-results"]').inner_text(timeout=10000)
	assert "Rechazo parcial" in results_text, results_text
	assert results_text.count("Aplicado") == 2, results_text
	assert results_text.count("Rechazado") == 1, results_text
	assert failed_id in results_text and "changed" in results_text.lower(), results_text
	views = {tid: cli_task_view(binary, project_dir, tid) for tid in ids}
	for tid in ids:
		if tid == failed_id:
			assert views[tid].get("assignees") == [ACTOR], views[tid]
			assert views[tid].get("title") == "Lote parcial R9-05 Dos editado", views[tid]
		else:
			assert views[tid].get("assignees") == ["Mikel"], views[tid]
	revisions = _api_task_revisions(server)
	applied_before_retry = {tid: revisions.get(tid) for tid in ids if tid != failed_id}
	summary_at_partial = _summary_text(page)
	assert "Acciones · 1" in summary_at_partial, summary_at_partial
	page.locator('[data-testid="studio-batch-retry"]').click(timeout=10000)
	page.wait_for_function("""() => {
	  const el = document.querySelector('[data-testid="studio-batch-results"]');
	  return !!el && (el.textContent || '').includes('Lote completado');
	}""", timeout=30000)
	page.wait_for_timeout(800)
	views_after = {tid: cli_task_view(binary, project_dir, tid) for tid in ids}
	for tid in ids:
		assert views_after[tid].get("assignees") == ["Mikel"], (tid, views_after[tid])
	revisions_after = _api_task_revisions(server)
	for tid, rev_before in applied_before_retry.items():
		assert revisions_after.get(tid) == rev_before, (tid, rev_before, revisions_after.get(tid))
	page.locator('[data-testid="studio-batch-close"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-batch-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(600)
	return {
		"created_ids": ids,
		"failed_id": failed_id,
		"confirm_summary": confirm_text.strip(),
		"results_partial_head": results_text.strip()[:400],
		"applied_revisions_before_retry": applied_before_retry,
		"applied_revisions_after_retry": {tid: revisions_after.get(tid) for tid in applied_before_retry},
		"summary_at_partial": summary_at_partial,
		"failed_state_at_partial": {
			"title": views[failed_id].get("title"),
			"status": views[failed_id].get("status"),
			"assignees": views[failed_id].get("assignees"),
		},
		"assignees_after_retry": {tid: views_after[tid].get("assignees") for tid in ids},
	}


def _journey_lote_archivar(page: Any, server: WsServer, binary: Path,
                            project_dir: Path) -> dict[str, Any]:
	"""AC2: archivar visibles sin tocar la oculta seleccionada."""
	_goto_clean_board(page, server)
	id_a = _cli_create(binary, project_dir, "Archivo lote X9Q AAAA", ACTOR)
	id_b = _cli_create(binary, project_dir, "Archivo lote X9Q BBBB", ACTOR)
	id_c = _cli_create(binary, project_dir, "Oculta lote X9Q CCCC", ACTOR)
	status_c_before = str(cli_task_view(binary, project_dir, id_c).get("status"))
	_goto_clean_board(page, server)
	_open_filters(page)
	page.locator('[data-testid="studio-filter-text"]').fill("lote X9Q")
	page.locator('[data-testid="studio-filter-apply"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(900)
	assert {id_a, id_b, id_c} <= set(_dom_visible_ids(page)), _dom_visible_ids(page)
	page.locator("button", has_text="Seleccionar visibles").first.click(timeout=10000)
	page.wait_for_timeout(600)
	_open_filters(page)
	page.locator('[data-testid="studio-filter-text"]').fill("Archivo lote X9Q")
	page.locator('[data-testid="studio-filter-apply"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(900)
	assert set(_dom_visible_ids(page)) == {id_a, id_b}, _dom_visible_ids(page)
	page.locator("button", has_text="Acciones").first.click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-batch-dialog"]', timeout=15000)
	page.wait_for_timeout(500)
	dialog_text = page.locator('[data-testid="studio-organize-batch-dialog"]').inner_text(timeout=10000)
	assert "2 visibles" in dialog_text and "1 ocultas excluidas" in dialog_text, dialog_text
	page.locator('[data-testid="studio-batch-archive"]').click(timeout=10000)
	page.wait_for_timeout(500)
	confirm_text = page.locator('[data-testid="studio-batch-confirm-summary"]').inner_text(timeout=10000)
	assert id_a in confirm_text and id_b in confirm_text and "Archivar" in confirm_text, confirm_text
	assert id_c not in confirm_text, confirm_text
	page.locator('[data-testid="studio-batch-confirm"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-batch-results"]', timeout=30000)
	page.wait_for_timeout(800)
	results_text = page.locator('[data-testid="studio-batch-results"]').inner_text(timeout=10000)
	assert "Rechazado" not in results_text, results_text
	page.locator('[data-testid="studio-batch-close"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-batch-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(600)
	view_a = cli_task_view(binary, project_dir, id_a)
	view_b = cli_task_view(binary, project_dir, id_b)
	view_c = cli_task_view(binary, project_dir, id_c)
	assert view_a.get("archived") is True and view_b.get("archived") is True, (view_a, view_b)
	assert view_c.get("archived") is False, view_c
	assert str(view_c.get("status")) == status_c_before, (view_c, status_c_before)
	return {
		"archived_ids": [id_a, id_b],
		"hidden_id": id_c,
		"hidden_status_before": status_c_before,
		"hidden_status_after": str(view_c.get("status")),
		"confirm_summary": confirm_text.strip(),
	}
def _journey_fallback(browser: Any, server: WsServer) -> dict[str, Any]:
	"""Classic presentation intact: inline filter panel, no organize drawer."""
	ctx = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
	                           timezone_id="Europe/Madrid", color_scheme="light")
	ctx.add_init_script("try { localStorage.setItem('hodei.studioNavigation', 'false'); } catch (e) {}")
	page = ctx.new_page()
	try:
		page.goto(server.address + "/projects/hod/board")
		page.wait_for_timeout(2500)
		topbar_count = page.locator('[data-testid="studio-topbar"]').count()
		page.locator('[data-testid="task-filter-open"]').click(timeout=10000)
		page.wait_for_timeout(800)
		organize_count = page.locator('[data-testid*="studio-organize-"]').count()
		body_text = page.locator("body").inner_text(timeout=10000)
		detail = {
			"topbar_count": topbar_count,
			"organize_drawer_count": organize_count,
			"classic_assignee_visible": "Assignee" in body_text,
			"classic_status_visible": "Status" in body_text,
		}
		assert topbar_count == 0 and organize_count == 0, detail
		assert detail["classic_assignee_visible"], detail
		return detail
	finally:
		ctx.close()


def _journey_sin_asignar(page: Any, server: WsServer, binary: Path,
                         project_dir: Path) -> dict[str, Any]:
	"""«Sin asignar» real en servidor: guardar, reabrir y cotejar API = CLI = tablero."""
	created_id = _cli_create(binary, project_dir, "Sin responsable R9-05 Uno", "")
	_goto_clean_board(page, server)
	_open_filters(page)
	page.locator('[data-testid="studio-filter-assignee"]').select_option(label="Sin asignar", timeout=10000)
	page.locator('[data-testid="studio-filter-apply"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(900)
	order_before_save = _dom_visible_ids(page)
	assert created_id in order_before_save, (created_id, order_before_save)
	_open_views(page)
	page.locator('[data-testid="studio-view-name"]').fill("R9-05 Sin asignar")
	page.locator('[data-testid="studio-view-save"]').click(timeout=10000)
	page.wait_for_function(
		"""(name) => Array.from(document.querySelectorAll('[data-testid="studio-view-load"]'))
		  .some(b => (b.textContent || '').includes(name))""",
		arg="R9-05 Sin asignar", timeout=15000)
	page.wait_for_timeout(600)
	with urllib.request.urlopen(
			server.address + f"/projects/hod/api/work/saved-queries?actor={ACTOR}", timeout=20) as resp:
		listed = json.loads(resp.read().decode("utf-8")).get("savedQueries") or []
	mine = [q for q in listed if q.get("title") == "R9-05 Sin asignar"]
	assert len(mine) == 1, listed
	view_id = str(mine[0]["id"])
	conserved = mine[0].get("filter") or {}
	assert conserved.get("withoutAssigneeOnly") is True, conserved
	assert not conserved.get("unassignedIterationOnly"), conserved
	assert not conserved.get("assignee"), conserved
	with urllib.request.urlopen(
			server.address + f"/projects/hod/api/work/saved-queries/{view_id}/execute?actor={ACTOR}",
			timeout=20) as resp:
		execution = json.loads(resp.read().decode("utf-8"))
	api_ids = [str(item["taskId"]) for item in execution.get("items") or []]
	code, cli_exec_payload, cli_exec_out = _cli_json(
		binary, project_dir, ["work", "saved-queries", "execute", view_id, "--actor", ACTOR, "--json"])
	assert code == 0 and isinstance(cli_exec_payload, dict), cli_exec_out[:300]
	cli_exec_ids = [str(item["taskId"]) for item in cli_exec_payload.get("items") or []]
	cli_list_ids = [str(task["id"]) for task in _cli_list(
		binary, project_dir, ["--unassigned", "--sort", "id"])]
	assert api_ids == cli_exec_ids == cli_list_ids, (api_ids, cli_exec_ids, cli_list_ids)
	assert set(api_ids) == set(order_before_save), (api_ids, order_before_save)
	# «Sin iteracion» es otra clausula: su conjunto cubre a las sin responsable
	# en esta semilla sin iteraciones, pero no coincide con ellas.
	req = urllib.request.Request(
		server.address + "/projects/hod/api/work/saved-queries",
		data=json.dumps({"id": "iter-probe-r9-05", "title": "Iter probe",
		                 "actor": ACTOR, "filter": {"unassigned": True}}).encode("utf-8"),
		headers={"Content-Type": "application/json"}, method="POST")
	with urllib.request.urlopen(req, timeout=20) as resp:
		json.loads(resp.read().decode("utf-8"))
	with urllib.request.urlopen(
			server.address + f"/projects/hod/api/work/saved-queries/iter-probe-r9-05/execute?actor={ACTOR}",
			timeout=20) as resp:
		iter_execution = json.loads(resp.read().decode("utf-8"))
	iter_ids = [str(item["taskId"]) for item in iter_execution.get("items") or []]
	assert set(api_ids) < set(iter_ids), (api_ids, iter_ids)
	# Limpiar y reabrir: el orden del tablero se reproduce exactamente.
	page.keyboard.press("Escape")
	page.wait_for_selector('[data-testid="studio-organize-views-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(500)
	_open_filters(page)
	page.locator('[data-testid="studio-filter-clear"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', state="detached", timeout=15000)
	page.wait_for_timeout(900)
	_open_views(page)
	page.locator('[data-testid="studio-view-load"]', has_text="R9-05 Sin asignar").first.click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-organize-views-dialog"]', state="detached", timeout=15000)
	_wait_card_count(page, len(api_ids))
	board_after = _dom_visible_ids(page)
	assert board_after == order_before_save, (board_after, order_before_save)
	return {
		"created_unassigned_id": created_id,
		"view_id": view_id,
		"conserved_filter": conserved,
		"api_execution_ids": api_ids,
		"cli_execution_ids": cli_exec_ids,
		"cli_task_list_unassigned_sorted_ids": cli_list_ids,
		"iteration_only_ids_count": len(iter_ids),
		"iteration_only_superset_of_unassigned": set(api_ids) < set(iter_ids),
		"board_order_before_save": order_before_save,
		"board_order_after_reopen": board_after,
		"board_order_equal": board_after == order_before_save,
		"url_after_reopen": page.url,
	}


def _journey_slug_colision(page: Any, server: WsServer, binary: Path,
                           project_dir: Path) -> dict[str, Any]:
	"""Colision de slug: la UI sufija global; el POST directo reemplaza por id."""
	_goto_clean_board(page, server)
	_open_views(page)
	name_box = page.locator('[data-testid="studio-view-name"]')
	save_btn = page.locator('[data-testid="studio-view-save"]')
	name_box.fill("Colision R9-05")
	save_btn.click(timeout=10000)
	page.wait_for_function(
		"""() => Array.from(document.querySelectorAll('[data-testid="studio-view-load"]'))
		  .filter(b => (b.textContent || '').includes('Colision R9-05')).length >= 1""",
		timeout=15000)
	page.wait_for_timeout(600)
	name_box.fill("Colision R9-05")
	save_btn.click(timeout=10000)
	page.wait_for_function(
		"""() => Array.from(document.querySelectorAll('[data-testid="studio-view-load"]'))
		  .filter(b => (b.textContent || '').includes('Colision R9-05')).length >= 2""",
		timeout=15000)
	page.wait_for_timeout(600)
	page.keyboard.press("Escape")
	page.wait_for_selector('[data-testid="studio-organize-views-dialog"]', state="detached", timeout=15000)
	with urllib.request.urlopen(
			server.address + "/projects/hod/api/work/saved-queries", timeout=20) as resp:
		listed = json.loads(resp.read().decode("utf-8")).get("savedQueries") or []
	colisiones = [q for q in listed if str(q.get("title") or "").startswith("Colision R9-05")]
	ui_ids = sorted(str(q.get("id")) for q in colisiones)
	ui_owners = sorted({str(q.get("owner") or "") for q in colisiones})
	assert ui_ids == ["colision-r9-05", "colision-r9-05-2"], colisiones
	# Regla real del POST HTTP: mismo id reemplaza, tambien entre actores.
	req = urllib.request.Request(
		server.address + "/projects/hod/api/work/saved-queries",
		data=json.dumps({"id": "colision-r9-05", "title": "Colision API",
		                 "actor": "Ane", "filter": {"text": "x"}}).encode("utf-8"),
		headers={"Content-Type": "application/json"}, method="POST")
	with urllib.request.urlopen(req, timeout=20) as resp:
		saved = json.loads(resp.read().decode("utf-8"))
	with urllib.request.urlopen(
			server.address + "/projects/hod/api/work/saved-queries", timeout=20) as resp:
		after = json.loads(resp.read().decode("utf-8")).get("savedQueries") or []
	same_id = [q for q in after if q.get("id") == "colision-r9-05"]
	assert len(same_id) == 1 and str(same_id[0].get("owner") or "") == "Ane", same_id
	return {
		"ui_same_name_ids": ui_ids,
		"ui_same_name_owners": ui_owners,
		"ui_rule": "sufijo global contra el registro completo (sin reemplazo)",
		"api_post_same_id_owner_after": str(same_id[0].get("owner") or ""),
		"api_post_same_id_title_after": str(same_id[0].get("title") or ""),
		"api_rule": "reemplazo por id entre actores en el POST HTTP",
		"api_saved_owner": str(saved.get("owner") or ""),
	}


def run_journeys(browser: Any, server: WsServer, binary: Path,
                 project_dir: Path) -> tuple[dict[str, Any], str]:
	"""Real AC1/AC2/AC3 journeys with CLI readback after every write."""
	results: dict[str, Any] = {}
	view_box = {"id": ""}

	context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
	                              timezone_id="Europe/Madrid", color_scheme="light")
	context.add_init_script(
		"try { localStorage.setItem('hodei.studioNavigation', 'on');"
		" localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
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
			try:
				_close_drawer(page)
			except Exception:
				pass

	def journey_vistas() -> dict[str, Any]:
		detail = _journey_vistas(page, server, binary, project_dir)
		view_box["id"] = str(detail.get("view_id") or "")
		return detail

	record("filtros_borrador_y_cotejo", lambda: _journey_filtros(page, server, binary, project_dir))
	record("vistas_guardar_reabrir_cotejo", journey_vistas)
	record("vistas_por_actor", lambda: _journey_actor_views(page, server))
	record("sin_asignar_cotejo", lambda: _journey_sin_asignar(page, server, binary, project_dir))
	record("slug_colision", lambda: _journey_slug_colision(page, server, binary, project_dir))
	record("lote_oculta_parte_visible", lambda: _journey_lote_ocultas(page, server, binary, project_dir))
	record("lote_rechazo_parcial_reintento", lambda: _journey_lote_parcial(page, server, binary, project_dir))
	record("lote_archivar_visibles", lambda: _journey_lote_archivar(page, server, binary, project_dir))
	record("fallback_clasico", lambda: _journey_fallback(browser, server))
	results["_page_errors"] = page_errors[:10]
	context.close()
	return results, view_box["id"]



def api_checks(server: WsServer, binary: Path, project_dir: Path,
               view_id: str) -> dict[str, Any]:
	"""Direct API negatives: stale revision, actor-less save, journey view listed."""
	out: dict[str, Any] = {}
	title_before = cli_task_view(binary, project_dir, "HOD-101").get("title")
	req = urllib.request.Request(
		server.address + "/projects/hod/api/tasks/HOD-101",
		data=json.dumps({"title": "Titulo con revision obsoleta",
		                 "expectedRevision": "0" * 64}).encode("utf-8"),
		headers={"Content-Type": "application/json"},
		method="PUT",
	)
	try:
		with urllib.request.urlopen(req, timeout=20) as resp:
			out["stale_revision_update"] = {"http_status": resp.status,
			                                "body": resp.read().decode("utf-8", "replace")[:600]}
	except urllib.error.HTTPError as exc:
		out["stale_revision_update"] = {"http_status": exc.code,
		                                "body": exc.read().decode("utf-8", "replace")[:600]}
	title_after = cli_task_view(binary, project_dir, "HOD-101").get("title")
	out["stale_revision_no_mutation"] = bool(title_before == title_after)
	out["hod101_title"] = title_after

	req2 = urllib.request.Request(
		server.address + "/projects/hod/api/work/saved-queries",
		data=json.dumps({"id": "sin-actor-r9-05", "title": "Sin actor", "filter": {}}).encode("utf-8"),
		headers={"Content-Type": "application/json"},
		method="POST",
	)
	try:
		with urllib.request.urlopen(req2, timeout=20) as resp:
			out["saved_query_without_actor"] = {"http_status": resp.status,
			                                     "body": resp.read().decode("utf-8", "replace")[:300]}
	except urllib.error.HTTPError as exc:
		out["saved_query_without_actor"] = {"http_status": exc.code,
		                                    "body": exc.read().decode("utf-8", "replace")[:300]}

	with urllib.request.urlopen(server.address + "/projects/hod/api/work/saved-queries", timeout=20) as resp:
		listed = json.loads(resp.read().decode("utf-8")).get("savedQueries") or []
	listed_ids = [str(q.get("id")) for q in listed if isinstance(q, dict)]
	out["saved_query_listed_ids"] = listed_ids
	out["journey_view_listed"] = bool(view_id) and view_id in listed_ids
	with urllib.request.urlopen(
			server.address + f"/projects/hod/api/work/saved-queries?actor={ACTOR}", timeout=20) as resp:
		filtered = json.loads(resp.read().decode("utf-8")).get("savedQueries") or []
	filtered_owners = sorted({str(q.get("owner") or "").strip().lstrip("@").lower()
	                          for q in filtered if isinstance(q, dict)})
	out["actor_filtered_count"] = len(filtered)
	out["actor_filtered_owners"] = filtered_owners
	out["actor_filtered_only_own"] = bool(filtered) and filtered_owners == [ACTOR.lower()]
	all_owners = sorted({str(q.get("owner") or "").strip().lstrip("@").lower()
	                     for q in listed if isinstance(q, dict)})
	out["unfiltered_owners"] = all_owners
	out["unfiltered_contains_other_actor"] = "ane" in all_owners
	return out



def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	# Per-line strip: the first porcelain line loses its leading XY space to
	# git_text's trimming on some runs, which once produced a false breach.
	lines = [line.strip() for line in raw.splitlines() if "compat/evidence/hdb-312" not in line]
	return "\n".join(lines)


EXCEPTIONS = [
	"Regiones entregadas: en «filtros» y «vistas» se compara solo el cajon lateral (la superficie atenuada bajo el fondo es R9-04 y no entra); en «lote» se compara la region del tablero de HDB-311 con todo visible seleccionado, con slices por zona (pestanas/resumen R9-05; lane_heads, hod101_hod102, hod104_zone, hod105_card, hod106_card, other_cards y gaps_entre_tarjetas heredados) sobre la union de rects prototipo/candidato.",
	"Lote en escritorio (1440: 1,198 %; 1280: 1,460 %) supera el umbral solo por superficie R9-04 heredada: pestanas y resumen miden 0 px en los tres tamanos y los bordes maximos son 0. Delta exacto frente a HDB-311 board (dictamen, convencion union): HOD-104 +738/+638 px, HOD-105 +1208/+1058 px, HOD-106 +1167/+379 px a 1440/1280; lane_heads (867 px en ambos tamanos de escritorio) y las tarjetas HOD-101/HOD-102 (518+505 px) si son identicos a HDB-311 en escritorio (en movil el rect difiere por ser otra pantalla del prototipo y el total entra en tolerancia: 0,482 %). El «resto +599/+612» del dictamen es la diferencia entre el resto sin atribuir de la corrida 312 anterior (712 px a 1440 y 612 px a 1280, recibo de 62261da) y el resto del slicer de HDB-311 (113 px a 1440: contenido 8310 menos suma 8197; 0 px a 1280: contenido 7390 igual a la suma 7390; 0 px tambien a 390): es un delta de restos entre corridas y slicers, no un delta de tarjetas frente a HDB-311. La atribucion por banda perimetral (+721/+777/+777 px a 1440; interior +17/+75/+42) procede del analisis del dictamen goldfish y NO es medicion propia persistida en este recibo (sin clave ni codigo de medicion; ademas no cierra solo con banda mas interior: 777+75+352=1204 frente a +1208 en HOD-105 y 777+42+360=1179 frente a +1167 en HOD-106, con componentes no desglosados en el dictamen). La excepcion se apoya en lo persistido: la cascada medida en los landmarks de esta corrida (HOD-104 altura candidata -1,66 px con dy 0; HOD-105/HOD-106 dy -1,66 px en ambos tamanos de escritorio), los slices por zona de esta corrida con resto 0 y la identidad acotada de lane_heads y las tarjetas HOD-101/HOD-102 en escritorio. Con el slicer de union candidato/prototipo de esta corrida el resto es 0 px en los tres tamanos (medido por columnas: left/middle/right a 0): los 712/612 px que antes quedaban sin atribuir caen dentro de la union de hod105_card/hod106_card (la tira del desplazamiento de 1,66 px y su sombra), mientras gaps_entre_tarjetas mide 0 px en todos los tamanos, tambien como medicion y no como inferencia. Causa: dato (configuracion de estados, semilla NOT_IMPORTED/R9-20/HDB-336), no presentacion R9-05; excepcion acotada heredando la de HDB-311.",
	"Agrupacion y orden acotadas: «Agrupar tablero» ofrece los modos de carril reales (Sin grupos, Hito); «Proyecto» (R9-06) y «Responsable» (sin motor) quedan como opciones deshabilitadas nombradas. «Orden» conserva el orden manual del servidor; Prioridad y Vencimiento quedan deshabilitadas por ausencia de motor en Rust. Son controles presentes pero inertes por ausencia de la operacion en la autoridad Rust; no simulan efecto.",
	"Vistas: «Sin asignar» viaja como withoutAssigneeOnly ejecutado en Rust (fix de esta correccion: antes se guardaba como sin iteracion y reabria otro filtro; recorrido sin_asignar_cotejo lo ejercita API = CLI = tablero). El resto del filtro conservado es el WorkFilter de Rust (estados, responsable, una etiqueta, hito, texto). Sin campo en Rust quedan fuera varias etiquetas, tipo, proyecto, prioridad, estados excluidos, listas para empezar, preguntas, sin hito, la condicion de iteracion al reabrir en el tablero (se anuncia en el cajon y no se acopla al responsable) y la presentacion (disposicion/agrupacion/orden); el cajon anuncia las dimensiones no representables activas en vez de perderlas en silencio.",
	"Identificadores y aislamiento por actor: el POST HTTP reemplaza por id entre actores (regla real ejercitada en slug_colision por API directa), por lo que la UI sufija slugs contra el registro global completo. El listado del cajon pide ?actor= al servidor y devuelve solo las vistas del actor (ejercitado en api_checks); sin parametro, el endpoint sigue devolviendo la lista completa de todos los actores para la superficie Mi trabajo, y ejecutar por id no comprueba propiedad. No se afirma aislamiento total de servidor: hay filtro por actor en el listado del cajon y datos de otros actores en la respuesta sin parametro.",
	"Residual de presentacion en los cajones: 743 px en el interior de los selects nativos (responsable/hito/agrupar/orden, igual en los tres tamanos) y 494 px en el grupo guardar de vistas; cabecera, campos de texto y acciones miden 0. Entra en el umbral REQUIERE_REVISION (<=1 %).",
	"Lector de pantalla real: NOT_RUN (sin SR en el entorno; queda la evidencia de foco/teclado/ARIA de los recorridos).",
]



def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB312 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB312 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB312 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb312-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-312",
		"alcance": "R9-05 aplicar filtros, consultas y lotes visibles Studio (cajon Organizar tareas, Mis vistas por actor, Edicion por lotes)",
		"metodo": {
			"regions": "filtros/vistas = organize drawer x=[W-540,W) desktop / full viewport mobile cut from measured prototype panel rect (dimmed board excluded); lote = HDB-311 board region [234,60,W,H] desktop / [0,100,W,H] mobile with all visible selected",
			"bands": "filtros: cabecera/campos/acciones; vistas: cabecera/guardar/lista; lote: cabecera/pestanas/resumen/contenido cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile",
			"flats": f"median RGB patches within +/-{FLAT_TOLERANCE} per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel in Playwright against the Rust-served binary (actor Ilargia); every write re-read by CLI (task view/list --json, work saved-queries execute --json) with IDs and order cotejados and persisted; partial rejection forced by a CLI title edit between drawer confirm and execution (stale expectedRevision)",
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
			"r9_05_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-05"),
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
				journeys, view_id = run_journeys(browser, server1, Path(binary), project_dir1)
				negatives_api = api_checks(server1, Path(binary), project_dir1, view_id)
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
		                    if name != "_page_errors" and entry.get("result") != "PASS"]
		if journey_failures:
			integrity_failures.append(f"journey failures: {journey_failures}")
		if journeys.get("_page_errors"):
			integrity_failures.append(f"page errors during journeys: {journeys['_page_errors']}")
		api_ok = bool(
			negatives_api.get("stale_revision_update", {}).get("http_status") == 409
			and negatives_api.get("stale_revision_no_mutation")
			and negatives_api.get("saved_query_without_actor", {}).get("http_status") == 400
			and negatives_api.get("journey_view_listed")
			and negatives_api.get("actor_filtered_only_own")
			and negatives_api.get("unfiltered_contains_other_actor")
		)
		if negatives_api and not api_ok:
			integrity_failures.append(f"API negatives failed: {negatives_api}")
		receipt["negatives_api"] = negatives_api
		receipt["exceptions"] = EXCEPTIONS
		receipt["not_run"] = [
			"lector de pantalla real (sin SR en el entorno; evidencia de foco/teclado/ARIA en journeys)",
			"agrupacion Proyecto/Responsable y orden Prioridad/Vencimiento: sin motor en Rust (opciones deshabilitadas en el cajon, ver excepciones)",
		]
		receipt["risks"] = [
			"El cajon de filtros Studio cubre el subconjunto del prototipo (texto, responsable, hito, agrupacion, orden); el resto de filtros (estado, etiquetas, tipo, proyecto, prioridad) permanece en la presentacion clasica y en la URL/CLI.",
			"Guardar una vista conserva las dimensiones de WorkFilter (con «Sin asignar» como withoutAssigneeOnly ejecutado en Rust desde el fix); el aviso del cajon declara las no representables activas y la agrupacion/orden de presentacion no viaja en la consulta. El listado por actor del cajon lo filtra el servidor (?actor=); sin parametro el endpoint devuelve todos los actores y ejecutar por id no comprueba propiedad.",
			"El lote aplica el estado con tasks/move y el responsable con PUT por tarea: no es atomico entre tareas; el rechazo parcial conserva seleccion, motivo y reintento de fallidas en lugar de revertir lo aplicado.",
			"En Studio la seleccion sobrevive al ocultar (sin la poda clasica del tablero); el arrastre de seleccion y el lote mutan solo la parte visible y el cajon cuenta las ocultas excluidas.",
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
			"organize drawer and batch-selection regions within R9-05 tolerances and journeys pass"
			if product_pass else
			"organize drawer/batch diverges from Studio or a journey failed; see visual cases, journeys and exceptions (element_slices decompose each region)"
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
		print(f"HDB312 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB312 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB312 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB312 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0



def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB312-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-312", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb312-selftest-") as tmp:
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

		with tempfile.TemporaryDirectory(prefix="hdb312-region-") as tmp:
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
			ok_same = region_compare312(ref_p, same_p, (0, 0, 400, 200), "filtros")
			ok_shift = region_compare312(ref_p, shifted_p, (0, 0, 400, 200), "filtros")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			land = {"text": {"x": 20, "y": 20, "w": 40, "h": 20}}
			ok_sliced = region_compare312(ref_p, sliced_p, (0, 0, 400, 200), "filtros", None, land, land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-texto", groups.get("texto", {}).get("pixels_over") == 800, str(groups.get("texto", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB312-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB312-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB312-SELFTEST result: PASS")
	return 0



def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB312-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB312-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB312-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB312-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-05 filters, actor views and batches harness and receipt (HDB-312).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB312_KIT", "/tmp/muse-r9-hdb312")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-312")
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
