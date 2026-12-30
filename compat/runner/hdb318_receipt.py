#!/usr/bin/env python3
"""R9-09 flow + relations harness and receipt (HDB-318).

Extends the R9-08 harness family (``hdb317_receipt.py`` and ancestors):
the same kit reference verification, seed builder and isolation
discipline, plus the delivered Flujo and Relaciones region
comparisons, the real-browser link journeys with disk + CLI +
portfolio readback, the cycle and ambiguous-destination negatives
(real server refusals, nothing mutated), and the keyboard traversal
journey with project preservation on return.

The seed completion step (recorded in the receipt) establishes the
prototype's HOD-101 -> ND-101 cross-project link through the
candidate API before captures, because the R9-01 seed deliberately
did not import cross-project dependencies (HDB-308 map: R9-09
scope). The behavioural proof of that link is the journey that
unlinks and relinks it through the Relaciones tab.

Exit-code contract mirroring HDB-317:

- ``0`` — harness integrity holds. The product verdict lives in the
  receipt; ``--strict-product`` also exits ``1`` when it is not PASS.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):
Flujo — the board surface right of the rail, desktop
``x=[234,W)``, ``y=[0,H)``, mobile full viewport. Relaciones — the
wide sheet with the Relaciones tab active (HDB-314 geometry).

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
import hdb317_receipt as h317  # noqa: E402

STATES = ["flujo", "relaciones"]
DETAIL_SEED_KEY = "HOD-101"
REQUIREMENT_SEED_KEY = "ND-101"
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
RAIL_WIDTH = 234
EVIDENCE_DIR = REPO_ROOT / "compat" / "evidence" / "hdb-318"


def region_box_flujo(width: int, height: int) -> tuple[int, int, int, int]:
	if width <= 390:
		return (0, 0, width, height)
	return (RAIL_WIDTH, 0, width, height)


def region_box_relaciones(width: int, height: int) -> tuple[int, int, int, int]:
	return h317.region_box(width, height)


def region_box_for(state: str, width: int, height: int) -> tuple[int, int, int, int]:
	return region_box_flujo(width, height) if state == "flujo" else region_box_relaciones(width, height)


def edge_tolerance(width: int) -> float:
	return 6.0 if width <= 390 else 4.0


def _band_int(landmarks: dict[str, Any], key: str, fallback: int) -> int:
	rect = landmarks.get(key) or {}
	return int(round(float(rect["y"]))) if rect else fallback


def bands_flujo(landmarks: dict[str, Any], height: int) -> list[tuple[str, int, int]]:
	resumen_top = _band_int(landmarks, "resumen", 200)
	ruta_top = _band_int(landmarks, "ruta", resumen_top + 60)
	linked_top = _band_int(landmarks, "linked_head", ruta_top + 300)
	indep_top = _band_int(landmarks, "indep_head", linked_top + 160)
	return [
		("cabecera", 0, resumen_top),
		("resumen", resumen_top, ruta_top),
		("ruta", ruta_top, linked_top),
		("vinculadas", linked_top, indep_top),
		("independientes", indep_top, height),
	]


def bands_relaciones(landmarks: dict[str, Any], height: int) -> list[tuple[str, int, int]]:
	head = landmarks.get("head") or {}
	head_bottom = int(round(float(head["y"]) + float(head["h"]))) if head else 68
	tabs_top = _band_int(landmarks, "tabs", head_bottom + 120)
	parent_top = _band_int(landmarks, "parent_label", tabs_top + 60)
	dep_top = _band_int(landmarks, "dep_fieldset", parent_top + 220)
	doc_top = _band_int(landmarks, "doc_fieldset", dep_top + 200)
	ref_top = _band_int(landmarks, "ref_label", doc_top + 140)
	foot_top = _band_int(landmarks, "foot", height)
	return [
		("cabecera", 0, head_bottom),
		("titulo", head_bottom, tabs_top),
		("pestanas", tabs_top, parent_top),
		("principal_subtareas", parent_top, dep_top),
		("depende", dep_top, doc_top),
		("documentos", doc_top, ref_top),
		("referencias", ref_top, foot_top),
		("pie", foot_top, height),
	]


def bands_for(state: str, landmarks: dict[str, Any], height: int) -> list[tuple[str, int, int]]:
	return bands_flujo(landmarks, height) if state == "flujo" else bands_relaciones(landmarks, height)


def _ones(source: dict[str, Any], key: str) -> list[Any]:
	rect = source.get(key)
	return [rect] if rect else []


def _many(source: dict[str, Any], key: str) -> list[Any]:
	value = source.get(key)
	return [rect for rect in value if rect] if isinstance(value, list) else _ones(source, key)


def _slice_groups318(state: str, proto: dict[str, Any], cand: dict[str, Any]) -> list[tuple[str, list[Any], list[Any]]]:
	if state == "flujo":
		raw = [
			("nodo_previo", _many(proto, "prev_nodes"), _many(cand, "prev_nodes")),
			("nodo_centro", _ones(proto, "center_node"), _ones(cand, "center_node")),
			("nodo_posterior", _many(proto, "after_nodes"), _many(cand, "after_nodes")),
			(
				"ruta",
				_ones(proto, "ruta") + _ones(proto, "pathgrid") + _ones(proto, "reason")
				+ _ones(proto, "vincular") + _ones(proto, "agent")
				+ _ones(proto, "label_prev") + _ones(proto, "label_center") + _ones(proto, "label_after"),
				_ones(cand, "ruta") + _ones(cand, "pathgrid") + _ones(cand, "reason")
				+ _ones(cand, "vincular") + _ones(cand, "agent")
				+ _ones(cand, "label_prev") + _ones(cand, "label_center") + _ones(cand, "label_after"),
			),
			(
				"listas_vinculadas",
				_ones(proto, "linked_head") + _many(proto, "linked_buttons"),
				_ones(cand, "linked_head") + _many(cand, "linked_buttons"),
			),
			(
				"listas_independientes",
				_ones(proto, "indep_head") + _many(proto, "indep_buttons"),
				_ones(cand, "indep_head") + _many(cand, "indep_buttons"),
			),
			(
				"marco",
				_ones(proto, "topbar") + _ones(proto, "titulo") + _ones(proto, "tabs") + _ones(proto, "resumen"),
				_ones(cand, "topbar") + _ones(cand, "titulo") + _ones(cand, "tabs") + _ones(cand, "resumen"),
			),
		]
	else:
		raw = [
			("cabecera", _ones(proto, "head"), _ones(cand, "head")),
			("titulo", _ones(proto, "title") + _ones(proto, "meta"), _ones(cand, "title") + _ones(cand, "meta")),
			("pestanas", _ones(proto, "tabs"), _ones(cand, "tabs")),
			(
				"principal_subtareas",
				_ones(proto, "parent_label") + _ones(proto, "subtareas"),
				_ones(cand, "parent_label") + _ones(cand, "subtareas"),
			),
			("depende", _ones(proto, "dep_fieldset"), _ones(cand, "dep_fieldset")),
			("documentos", _ones(proto, "doc_fieldset"), _ones(cand, "doc_fieldset")),
			(
				"referencias",
				_ones(proto, "ref_label") + _ones(proto, "referencias"),
				_ones(cand, "ref_label") + _ones(cand, "referencias"),
			),
			("pie", _ones(proto, "foot"), _ones(cand, "foot")),
		]
	return [(name, [r for r in rects if r], [r for r in cand_rects if r]) for name, rects, cand_rects in raw]


def element_slice_counts318(
	state: str, diff: Any, box: tuple[int, int, int, int], proto: dict[str, Any], cand: dict[str, Any]
) -> dict[str, Any]:
	"""Masked pixel attribution over prototype rects, in order (317 method)."""
	import numpy as np

	rx0, ry0 = box[0], box[1]
	claimed = np.zeros(diff.shape, dtype=bool)
	out: dict[str, Any] = {}
	total = 0
	for name, proto_rects, cand_rects in _slice_groups318(state, proto, cand):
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
			"rects clipped to the delivered region, attributed in group order "
			"with a claimed mask; groups plus remainder reconcile with the region total"
		),
		"groups": out,
		"sum_pixels_over": total,
		"region_pixels_over": region_total,
		"remainder_pixels_over": region_total - total,
		"remainder_note": (
			"El resto no atribuido a rects del prototipo es inferencia causal (desplazamientos "
			"en huecos entre rects, fondo y respiro de pagina), no medicion del slicer; "
			"el slicer solo mide los grupos."
		),
	}


def region_compare318(
	state: str,
	reference: Path,
	candidate: Path,
	box: tuple[int, int, int, int],
	bands: list[tuple[str, int, int]] | None = None,
	proto_landmarks: dict[str, Any] | None = None,
	cand_landmarks: dict[str, Any] | None = None,
) -> dict[str, Any]:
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
		slices = element_slice_counts318(state, diff, box, proto_landmarks, cand_landmarks)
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


PROTO_FLOW_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const rects = (els) => Array.from(els).map(rect);
  const textOf = (el) => (el?.textContent || '').trim();
  const box = document.querySelector('.box');
  const pathGrid = document.querySelector('.pathGrid');
  const nodes = pathGrid ? Array.from(pathGrid.querySelectorAll('.pathNode')) : [];
  const centerIdx = nodes.findIndex(n => n.classList.contains('focusNode'));
  const branchLabels = pathGrid ? Array.from(pathGrid.querySelectorAll(':scope > div > small')) : [];
  const buttonByText = (t) => Array.from(document.querySelectorAll('button')).find(b => textOf(b).startsWith(t)) || null;
  const headingByText = (t) => Array.from(document.querySelectorAll('h3')).find(h => textOf(h) === t) || null;
  const colsButtons = (head) => head?.nextElementSibling ? Array.from(head.nextElementSibling.querySelectorAll('button')) : [];
  const linkedHead = headingByText('Tareas con dependencias');
  const indepHead = headingByText('Trabajo independiente');
  const summaryEl = Array.from(document.querySelectorAll('div,span')).filter(e => /^\d+ visibles · \d+ completadas/.test(textOf(e))).sort((a,b) => a.textContent.length - b.textContent.length)[0];
  const tabBtn = buttonByText('Tablero');
  return {
    topbar: rect(document.querySelector('#topbar')),
    titulo: rect(document.querySelector('h1')),
    tabs: rect(tabBtn?.parentElement),
    resumen: rect(summaryEl),
    ruta: rect(box),
    pathgrid: rect(pathGrid),
    label_prev: rect(branchLabels[0]),
    label_center: rect(branchLabels[1]),
    label_after: rect(branchLabels[2]),
    prev_nodes: centerIdx > 0 ? nodes.slice(0, centerIdx).map(rect) : [],
    center_node: rect(centerIdx >= 0 ? nodes[centerIdx] : null),
    after_nodes: centerIdx >= 0 ? nodes.slice(centerIdx + 1).map(rect) : [],
    id_pill: rect(centerIdx >= 0 ? nodes[centerIdx].querySelector('.pill') : null),
    reason: rect(box ? Array.from(box.querySelectorAll('.pill')).at(-1) : null),
    vincular: rect(buttonByText('Vincular')),
    agent: rect(buttonByText('Ir al agente')),
    linked_head: rect(linkedHead),
    linked_buttons: colsButtons(linkedHead).map(rect),
    indep_head: rect(indepHead),
    indep_buttons: colsButtons(indepHead).map(rect),
  };
}
"""

CAND_FLOW_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const root = byId('studio-flow');
  const pathGrid = root ? root.querySelector('.studio-flow-path') : null;
  const nodes = pathGrid ? Array.from(pathGrid.querySelectorAll('.studio-flow-node')) : [];
  const centerIdx = nodes.findIndex(n => n.classList.contains('studio-flow-node-focus'));
  const branchLabels = pathGrid ? Array.from(pathGrid.querySelectorAll(':scope > .studio-flow-branch > small')) : [];
  const heads = root ? Array.from(root.querySelectorAll('h3.studio-flow-section-title')) : [];
  const buttonsByHead = (head) => head?.nextElementSibling ? Array.from(head.nextElementSibling.querySelectorAll('button')) : [];
  const linkedButtons = root ? Array.from(root.querySelectorAll('[data-testid^="studio-flow-linked-"]')) : [];
  const indepButtons = root ? Array.from(root.querySelectorAll('[data-testid^="studio-flow-independent-"]')) : [];
  return {
    topbar: rect(document.querySelector('.studio-topbar')),
    titulo: rect(Array.from(document.querySelectorAll('h1')).find(h => h.offsetParent !== null)),
    tabs: rect(byId('studio-layout-board')?.parentElement),
    resumen: rect((() => { const cand = Array.from(document.querySelectorAll('span,div')).filter(e => /^\d+ visibles · \d+ completadas/.test((e.textContent||'').trim())).sort((a,b) => a.textContent.length - b.textContent.length)[0]; return cand; })()),
    ruta: rect(root ? root.querySelector('.studio-flow-box') : null),
    pathgrid: rect(pathGrid),
    label_prev: rect(branchLabels[0]),
    label_center: rect(branchLabels[1]),
    label_after: rect(branchLabels[2]),
    prev_nodes: centerIdx > 0 ? nodes.slice(0, centerIdx).map(rect) : [],
    center_node: rect(centerIdx >= 0 ? nodes[centerIdx] : null),
    after_nodes: centerIdx >= 0 ? nodes.slice(centerIdx + 1).map(rect) : [],
    id_pill: rect(centerIdx >= 0 ? nodes[centerIdx].querySelector('.studio-flow-pill') : null),
    reason: rect(byId('studio-flow-reason')),
    vincular: rect(byId('studio-flow-link-open')),
    agent: rect(byId('studio-flow-agent')),
    linked_head: rect(heads[0]),
    linked_buttons: linkedButtons.map(rect),
    indep_head: rect(heads[1]),
    indep_buttons: indepButtons.map(rect),
  };
}
"""

PROTO_REL_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const textOf = (el) => (el?.textContent || '').trim();
  const body = document.querySelector('#tiBody');
  const fields = body ? Array.from(body.querySelectorAll('.field')) : [];
  const fieldByLabel = (prefix) => fields.find(f => textOf(f).startsWith(prefix)) || null;
  const parentField = fieldByLabel('Tarea principal');
  const depField = body ? Array.from(body.querySelectorAll('fieldset')).find(f => textOf(f).startsWith('Depende de')) : null;
  const docField = body ? Array.from(body.querySelectorAll('fieldset')).find(f => textOf(f).startsWith('Documentos y decisiones')) : null;
  const refField = fieldByLabel('Enlaces y referencias');
  const subsList = body ? Array.from(body.querySelectorAll('.tiList')).find(l => textOf(l).startsWith('Subtareas')) : null;
  const tabs = document.querySelector('#tiTabs');
  const foot = document.querySelector('.tiFoot');
  const footButton = (t) => foot ? Array.from(foot.querySelectorAll('button')).find(b => textOf(b).startsWith(t)) : null;
  return {
    panel: rect(document.querySelector('#panel')),
    head: rect(document.querySelector('#modalhead')),
    title: rect(document.querySelector('#tiTitle')),
    meta: rect(document.querySelector('.tiMeta')),
    meta_pill: rect(document.querySelector('.tiMeta .pill')),
    tabs: rect(tabs),
    tab_relaciones: rect(tabs ? Array.from(tabs.querySelectorAll('button')).find(b => textOf(b).startsWith('Relaciones')) : null),
    parent_label: rect(parentField),
    parent_select: rect(parentField?.querySelector('select')),
    subtareas: rect(subsList),
    dep_fieldset: rect(depField),
    doc_fieldset: rect(docField),
    ref_label: rect(refField),
    referencias: rect(refField?.querySelector('textarea')),
    foot: rect(foot),
    save: rect(foot?.querySelector('.main')),
    discard: rect(footButton('Descartar')),
  };
}
"""

CAND_REL_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const fieldByLabel = (prefix) => Array.from(document.querySelectorAll('.studio-task-panel label.studio-task-field')).find(f => (f.textContent || '').trim().startsWith(prefix)) || null;
  const pickByLegend = (prefix) => Array.from(document.querySelectorAll('.studio-task-panel fieldset.studio-task-pick')).find(f => (f.textContent || '').trim().startsWith(prefix)) || null;
  const parentField = fieldByLabel('Tarea principal');
  const refField = fieldByLabel('Enlaces y referencias');
  return {
    panel: rect(byId('studio-task-panel')),
    head: rect(document.querySelector('.studio-task-head')),
    title: rect(byId('studio-task-title')),
    meta: rect(document.querySelector('.studio-task-meta')),
    meta_pill: rect(document.querySelector('.studio-task-meta .studio-task-pill')),
    tabs: rect(document.querySelector('.studio-task-tabs')),
    tab_relaciones: rect(byId('studio-tab-relaciones')),
    parent_label: rect(parentField),
    parent_select: rect(byId('studio-task-parent')),
    subtareas: rect(document.querySelector('.studio-task-panel .studio-task-list')),
    dep_fieldset: rect(pickByLegend('Depende de')),
    doc_fieldset: rect(pickByLegend('Documentos y decisiones')),
    ref_label: rect(refField),
    referencias: rect(byId('studio-task-references')),
    foot: rect(document.querySelector('.studio-task-foot')),
    save: rect(byId('studio-task-save')),
    discard: rect(byId('studio-task-discard')),
  };
}
"""

FLOW_SCALAR_KEYS = [
	"topbar", "titulo", "tabs", "resumen", "ruta", "pathgrid",
	"label_prev", "label_center", "label_after", "center_node", "id_pill",
	"reason", "vincular", "agent", "linked_head", "indep_head",
]
FLOW_LIST_KEYS = ["prev_nodes", "after_nodes", "linked_buttons", "indep_buttons"]
REL_SCALAR_KEYS = [
	"panel", "head", "title", "meta", "tabs", "tab_relaciones",
	"parent_label", "parent_select", "subtareas", "dep_fieldset",
	"doc_fieldset", "ref_label", "referencias", "foot", "save", "discard",
]


def edge_compare318(state: str, proto: dict[str, Any], cand: dict[str, Any], width: int,
                    box: tuple[int, int, int, int] | None = None) -> dict[str, Any]:
	"""Edge deltas; only landmarks intersecting the delivered region verdict (AC5).

	Rects below the fold are recorded in deltas but do not count toward
	max_delta: the tolerances apply inside the delivered region only.
	"""
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0

	def intersects(rect: Any) -> bool:
		if box is None or not rect:
			return True
		return not (rect["x"] + rect["w"] <= box[0] or rect["y"] + rect["h"] <= box[1]
		            or rect["x"] >= box[2] or rect["y"] >= box[3])

	def absorb(name: str, delta: dict[str, Any], proto_rect: Any = None) -> None:
		nonlocal max_delta
		in_region = intersects(proto_rect)
		deltas[name] = {**delta, "in_delivered_region": in_region}
		if in_region and delta["max"] is not None:
			max_delta = max(max_delta, delta["max"])

	if state == "flujo":
		for key in FLOW_SCALAR_KEYS:
			absorb(key, _rect_delta(proto.get(key), cand.get(key)), proto.get(key))
		for key in FLOW_LIST_KEYS:
			prows = proto.get(key) or []
			crows = cand.get(key) or []
			for i in range(max(len(prows), len(crows))):
				p = prows[i] if i < len(prows) else None
				c = crows[i] if i < len(crows) else None
				absorb(f"{key}_{i}", _rect_delta(p, c), p)
	else:
		for key in REL_SCALAR_KEYS:
			absorb(key, _rect_delta(proto.get(key), cand.get(key)), proto.get(key))
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


def flat_points318(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	points: dict[str, tuple[float, float]] = {}
	if state == "flujo":
		pill = landmarks.get("id_pill")
		if pill:
			points["id_pill_tint"] = (pill["x"] + 3.0, pill["y"] + pill["h"] / 2.0)
		reason = landmarks.get("reason")
		if reason:
			points["reason_pill"] = (reason["x"] + 3.0, reason["y"] + reason["h"] / 2.0)
		center = landmarks.get("center_node")
		if center:
			points["center_paper"] = (center["x"] + center["w"] - 6.0, center["y"] + 8.0)
	else:
		meta_pill = landmarks.get("meta_pill")
		if meta_pill:
			points["pill_tint"] = (meta_pill["x"] + 3.0, meta_pill["y"] + meta_pill["h"] / 2.0)
		tab = landmarks.get("tab_relaciones")
		if tab:
			points["tab_on_tint"] = (tab["x"] + 3.0, tab["y"] + tab["h"] / 2.0)
		save = landmarks.get("save")
		if save:
			points["save_main"] = (save["x"] + 6.0, save["y"] + save["h"] / 2.0)
	return {
		name: (cx, cy)
		for name, (cx, cy) in points.items()
		if 2.0 <= cx <= width - 3.0 and 2.0 <= cy <= height - 3.0
	}


def _open_prototype_flujo(page: Any) -> None:
	page.locator("button", has_text="Flujo").first.click(timeout=10000)
	page.wait_for_selector(".pathNode", timeout=15000)
	page.wait_for_timeout(800)


def _open_prototype_relaciones(page: Any) -> None:
	page.locator(".taskcard .tasktitle").first.click(timeout=10000)
	page.wait_for_selector("#tiTitle", timeout=10000)
	page.wait_for_timeout(500)
	page.locator("#tiTabs button", has_text="Relaciones").first.click(timeout=10000)
	page.wait_for_timeout(800)


def _open_candidate_flujo(page: Any) -> None:
	page.locator('[data-testid="studio-layout-flow"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-flow-node-center"]', timeout=20000)
	page.wait_for_timeout(900)


def _open_candidate_relaciones(page: Any, allocated_id: str) -> None:
	h317._open_candidate_detalle(page, allocated_id)
	page.locator('[data-testid="studio-tab-relaciones"]').click(timeout=10000)
	page.wait_for_selector('[data-testid^="studio-relation-dep-"]', state="attached", timeout=20000)
	page.wait_for_timeout(900)


PROTO_STYLE_SELECTORS = {
	"center_node": ".focusNode",
	"save_main": ".tiFoot .main",
	"pill": ".tiMeta .pill",
}

CAND_STYLE_SELECTORS = {
	"center_node": '[data-testid="studio-flow-node-center"]',
	"save_main": '[data-testid="studio-task-save"]',
	"pill": ".studio-task-meta .studio-task-pill",
}


def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
	"""Render both prototype surfaces locally: landmarks, styles, raster check."""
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
		_open_prototype_flujo(page)
		page.evaluate("document.fonts.ready")
		landmarks[f"flujo-{width}"] = page.evaluate(PROTO_FLOW_LANDMARKS_JS)
		shot = outdir / f"flujo-{width}.png"
		page.screenshot(path=str(shot), animations="disabled")
		screenshots[f"flujo-{width}"] = shot
		page.close()
		page = browser.new_page(viewport={"width": width, "height": height}, locale="en-US",
		                        timezone_id="Europe/Madrid", color_scheme="light")
		try:
			page.clock.set_fixed_time(FIXED_TIME_UTC)
		except Exception:
			pass
		page.goto(html.as_uri())
		page.wait_for_selector(".taskcard", timeout=30000)
		page.wait_for_timeout(800)
		_open_prototype_relaciones(page)
		page.evaluate("document.fonts.ready")
		landmarks[f"relaciones-{width}"] = page.evaluate(PROTO_REL_LANDMARKS_JS)
		if width == 1440:
			styles = h317.style_probe(page, PROTO_STYLE_SELECTORS)
		shot = outdir / f"relaciones-{width}.png"
		page.screenshot(path=str(shot), animations="disabled")
		screenshots[f"relaciones-{width}"] = shot
		page.close()
	same_rasterizer: dict[str, Any] = {}
	for key, shot in screenshots.items():
		state, width_s = key.rsplit("-", 1)
		width = int(width_s)
		height = 900 if width == 1440 else 720 if width == 1280 else 844
		box = region_box_for(state, width, height)
		reference = kit_root / "referencia" / "pantallas" / f"{key}.png"
		cmp_result = region_compare318(state, reference, shot, box)
		same_rasterizer[key] = {
			"pct_over_threshold": cmp_result.get("pct_over_threshold"),
			"pixels_over": cmp_result.get("pixels_over"),
			"region_pixels": cmp_result.get("region_pixels"),
		}
	return {"landmarks": landmarks, "screenshots": screenshots, "styles_1440": styles,
	        "same_rasterizer": same_rasterizer}


def _control_inventory(state: str, proto: dict[str, Any], cand: dict[str, Any],
                       box: tuple[int, int, int, int]) -> dict[str, Any]:
	absent: list[str] = []
	for key, proto_val in proto.items():
		if proto_val is None or proto_val == []:
			continue
		cand_val = cand.get(key)
		if isinstance(proto_val, list):
			if not isinstance(cand_val, list) or any(c is None for c in cand_val) or len(cand_val) != len(proto_val):
				absent.append(key)
		elif cand_val is None:
			absent.append(key)
	if state == "flujo":
		interactive = {"tabs", "vincular", "agent", "center_node", "linked_head", "indep_head"}
		interactive_absent = [k for k in absent if k in interactive or k.startswith(("prev_nodes", "after_nodes", "linked_buttons", "indep_buttons"))]
	else:
		interactive_absent = [k for k in absent if k in ("tabs", "tab_relaciones", "save", "discard", "parent_select", "dep_fieldset", "doc_fieldset", "referencias")]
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
	}


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str, detail_allocated_id: str) -> list[dict[str, Any]]:
	"""Capture the six Visual.csv R9-09 cases (flujo + relaciones x 3 sizes)."""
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
			if state == "flujo":
				page.goto(server.address + "/projects/hod/board")
				page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
				page.wait_for_timeout(1100)
				_open_candidate_flujo(page)
			else:
				page.goto(server.address + "/projects/hod/board")
				page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
				page.wait_for_timeout(1100)
				_open_candidate_relaciones(page, detail_allocated_id)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			cand_landmarks = page.evaluate(CAND_FLOW_LANDMARKS_JS if state == "flujo" else CAND_REL_LANDMARKS_JS)
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_for(state, proto_landmarks, height)
			reference = kit_root / "referencia" / "pantallas" / f"{state}-{width}.png"
			box = region_box_for(state, width, height)
			pixels = region_compare318(state, reference, shot, box, bands, proto_landmarks, cand_landmarks)
			edges = edge_compare318(state, proto_landmarks, cand_landmarks, width, box)
			flats = flat_compare(reference, shot, flat_points318(state, proto_landmarks, width, height))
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
				"control_inventory": _control_inventory(state, proto_landmarks, cand_landmarks, box),
			})
			page.close()
		context.close()
	return cases


def _http_json(method: str, url: str, payload: dict[str, Any] | None = None) -> tuple[int, Any]:
	data = json.dumps(payload).encode("utf-8") if payload is not None else None
	req = urllib.request.Request(url, data=data, method=method,
	                             headers={"Content-Type": "application/json"} if data else {})
	try:
		with urllib.request.urlopen(req, timeout=30) as resp:
			body = resp.read().decode("utf-8", "replace")
			return resp.status, json.loads(body) if body else None
	except urllib.error.HTTPError as exc:
		body = exc.read().decode("utf-8", "replace")
		try:
			parsed = json.loads(body)
		except Exception:
			parsed = body
		return exc.code, parsed


def api_task(server: WsServer, slug: str, task_id: str) -> dict[str, Any]:
	status, payload = _http_json("GET", f"{server.address}/projects/{slug}/api/tasks/{task_id}")
	if status != 200 or not isinstance(payload, dict):
		raise RuntimeError(f"API task view {slug}/{task_id} status={status} payload={payload!r}")
	return payload


def seed_complete_link(server: WsServer, binary: Path, project_dirs: dict[str, Path],
                       links: list[tuple[str, str, list[str]]]) -> dict[str, Any]:
	"""Establish the prototype's cross-project links through the candidate API.

	Links: (owner slug, task id, dependency ids). The prototype seed
	contains HOD-101 -> ND-101 and HOD-102 -> PK-101; the R9-01 builder
	imported neither (cross-project, R9-09 scope), so both are created
	here through the same workspace endpoint the UI journeys exercise.
	"""
	records = []
	ok_all = True
	for slug, task_id, deps in links:
		before = api_task(server, slug, task_id)
		status, payload = _http_json(
			"PUT", f"{server.address}/projects/{slug}/api/tasks/{task_id}",
			{"dependencies": deps, "expectedRevision": before.get("revision")},
		)
		after = api_task(server, slug, task_id)
		cli = cli_task_view(Path(binary), project_dirs[slug], task_id)
		ok = bool(status == 200 and cli.get("dependencies") == deps and after.get("dependencies") == deps)
		ok_all = ok_all and ok
		records.append({
			"slug": slug, "task": task_id, "dependencies": deps, "status": status,
			"response_dependencies": (payload or {}).get("dependencies") if isinstance(payload, dict) else None,
			"api_dependencies_after": after.get("dependencies"),
			"cli_dependencies": cli.get("dependencies"),
			"ok": ok,
		})
	return {"method": "PUT /projects/<slug>/api/tasks/<id> {dependencies, expectedRevision}",
	        "links": records, "ok": ok_all}


def task_file_hashes(project_dirs: list[Path]) -> dict[str, str]:
	out: dict[str, str] = {}
	for project_dir in project_dirs:
		base = project_dir / "backlog" / "tasks"
		if not base.is_dir():
			continue
		for path in sorted(base.rglob("*.md")):
			out[str(path.relative_to(project_dir))] = sha256_file(path)
	return out


def changed_files(before: dict[str, str], after: dict[str, str]) -> list[str]:
	return sorted(k for k in set(before) | set(after) if before.get(k) != after.get(k))


def _frontmatter_of(path: Path) -> dict[str, str]:
	fields: dict[str, str] = {}
	in_fm = False
	for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
		if line.strip() == "---":
			in_fm = not in_fm
			continue
		if in_fm and ":" in line and not line.startswith((" ", "-", "[")):
			key, _, value = line.partition(":")
			fields[key.strip()] = value.strip()
	return fields


def frontmatter_diff(path_before: Path, path_after: Path) -> dict[str, Any]:
	before = _frontmatter_of(path_before)
	after = _frontmatter_of(path_after)
	diff = {}
	for key in sorted(set(before) | set(after)):
		if before.get(key) != after.get(key):
			diff[key] = {"before": before.get(key), "after": after.get(key)}
	return diff


def find_task_file(project_dir: Path, task_id: str) -> Path:
	base = project_dir / "backlog" / "tasks"
	for path in sorted(base.rglob("*.md")):
		if _frontmatter_of(path).get("id") == task_id:
			return path
	raise RuntimeError(f"task file for {task_id} not found under {base}")


def cli_dependencies(binary: Path, project_dir: Path, task_id: str) -> Any:
	return cli_task_view(Path(binary), project_dir, task_id).get("dependencies")


def _backup_tasks(work_root: Path, project_dirs: list[Path], label: str) -> Path:
	backup = work_root / f"backup-{label}"
	if backup.exists():
		shutil.rmtree(backup)
	backup.mkdir(parents=True)
	for project_dir in project_dirs:
		src = project_dir / "backlog" / "tasks"
		if src.is_dir():
			shutil.copytree(src, backup / project_dir.name / "tasks")
	return backup


def _restore_tasks(backup: Path, project_dirs: list[Path]) -> None:
	for project_dir in project_dirs:
		src = backup / project_dir.name / "tasks"
		dst = project_dir / "backlog" / "tasks"
		if src.is_dir():
			if dst.exists():
				shutil.rmtree(dst)
			shutil.copytree(src, dst)


def _new_journey_page(browser: Any, server: WsServer) -> Any:
	context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
	                              timezone_id="Europe/Madrid", color_scheme="light")
	context.add_init_script(
		"try { localStorage.setItem('hodei.studioNavigation', 'on'); } catch (e) {}"
	)
	page = context.new_page()
	try:
		page.clock.set_fixed_time(FIXED_TIME_UTC)
	except Exception:
		pass
	page._hdb318_context = context  # type: ignore[attr-defined]
	return page


def _close_journey_page(page: Any) -> None:
	context = getattr(page, "_hdb318_context", None)
	page.close()
	if context is not None:
		context.close()


def _active_testid(page: Any) -> Any:
	return page.evaluate(
		"() => document.activeElement ? (document.activeElement.getAttribute('data-testid') || document.activeElement.tagName) : null"
	)


def _center_text(page: Any) -> str:
	return page.locator('[data-testid="studio-flow-node-center"]').inner_text(timeout=10000)


def _save_and_wait_close(page: Any) -> None:
	page.locator('[data-testid="studio-task-save"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=20000)
	page.wait_for_timeout(900)


def _save_link_dialog(page: Any) -> None:
	page.locator('[data-testid="studio-flow-link-save"]').click(timeout=10000)
	page.wait_for_selector('[data-testid="studio-flow-link-dialog"]', state="hidden", timeout=20000)
	page.wait_for_timeout(900)


def journey_relaciones_link(browser: Any, server: WsServer, binary: Path, hod_dir: Path, nd_dir: Path,
                            hod_id: str, nd_id: str, work_root: Path) -> dict[str, Any]:
	"""AC2: unlink and relink HOD-101 -> ND-101 from Relaciones, CLI both ends."""
	backup = _backup_tasks(work_root, [hod_dir, nd_dir], "relaciones")
	page_errors: list[str] = []
	page = _new_journey_page(browser, server)
	page.on("pageerror", lambda exc: page_errors.append(str(exc)))
	record: dict[str, Any] = {"page_errors": page_errors}
	hod_file = find_task_file(hod_dir, hod_id)
	try:
		dirs = [hod_dir, nd_dir]
		page.goto(server.address + "/projects/hod/board")
		page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
		page.wait_for_timeout(1100)
		_open_candidate_relaciones(page, hod_id)
		dep_box = page.locator(f'[data-testid="studio-relation-dep-{nd_id}"]')
		record["initial_checked"] = bool(dep_box.is_checked())
		before_unlink = task_file_hashes(dirs)
		file_before_unlink = hod_file.read_bytes()
		dep_box.uncheck(timeout=10000)
		_save_and_wait_close(page)
		after_unlink = task_file_hashes(dirs)
		record["unlink"] = {
			"cli_hod_dependencies": cli_dependencies(binary, hod_dir, hod_id),
			"cli_nd_dependencies": cli_dependencies(binary, nd_dir, nd_id),
			"changed_files": changed_files(before_unlink, after_unlink),
		}
		tmp_before = work_root / "hod101-before-unlink.md"
		tmp_before.write_bytes(file_before_unlink)
		record["unlink"]["frontmatter_diff"] = frontmatter_diff(tmp_before, hod_file)
		# Relink through the same tab.
		page.goto(server.address + "/projects/hod/board")
		page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
		page.wait_for_timeout(1100)
		_open_candidate_relaciones(page, hod_id)
		dep_box = page.locator(f'[data-testid="studio-relation-dep-{nd_id}"]')
		record["after_unlink_checked"] = bool(dep_box.is_checked())
		before_relink = task_file_hashes(dirs)
		file_before_relink = hod_file.read_bytes()
		dep_box.check(timeout=15000)
		_save_and_wait_close(page)
		after_relink = task_file_hashes(dirs)
		record["relink"] = {
			"cli_hod_dependencies": cli_dependencies(binary, hod_dir, hod_id),
			"cli_nd_dependencies": cli_dependencies(binary, nd_dir, nd_id),
			"changed_files": changed_files(before_relink, after_relink),
		}
		tmp_before.write_bytes(file_before_relink)
		record["relink"]["frontmatter_diff"] = frontmatter_diff(tmp_before, hod_file)
		# Both ends by CLI: portfolio traversal resolves the cross link.
		proc = subprocess.run(
			[str(binary), "portfolio", "list", "--source", str(hod_dir), "--source", str(nd_dir), "--json"],
			stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=120, check=False,
		)
		record["portfolio_cli"] = {"exit": proc.returncode,
		                           "stdout_tail": proc.stdout[-600:],
		                           "resolved": f'"{nd_id}"' in proc.stdout and f'"{hod_id}"' in proc.stdout}
		try:
			payload = json.loads(proc.stdout[proc.stdout.index("{"):])
			record["portfolio_cli"]["payload"] = payload
		except Exception as exc:  # noqa: BLE001
			record["portfolio_cli"]["parse_error"] = str(exc)
		# Eligibility explanation for both ends (single-project corpora).
		for label, proj_dir, tid in (("hod", hod_dir, hod_id), ("nd", nd_dir, nd_id)):
			explain = subprocess.run(
				[str(binary), "task", "explain", tid, "--json"],
				cwd=str(proj_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
				text=True, timeout=60, check=False,
			)
			try:
				record[f"eligibility_cli_{label}"] = {
					"exit": explain.returncode,
					"payload": json.loads(explain.stdout[explain.stdout.index("{"):]),
				}
			except Exception:
				record[f"eligibility_cli_{label}"] = {"exit": explain.returncode,
				                                       "stdout": explain.stdout[:800],
				                                       "stderr": explain.stderr[:300]}
		status, payload = _http_json("GET", f"{server.address}/projects/hod/api/tasks/{hod_id}/eligibility")
		record["eligibility_api_hod"] = {"status": status, "payload": payload}
		record["result"] = "PASS" if (
			record["initial_checked"] is True
			and record["unlink"]["cli_hod_dependencies"] == []
			and record["unlink"]["cli_nd_dependencies"] == []
			and record["unlink"]["changed_files"] == [str(hod_file.relative_to(hod_dir))]
			and record["after_unlink_checked"] is False
			and record["relink"]["cli_hod_dependencies"] == [nd_id]
			and record["relink"]["changed_files"] == [str(hod_file.relative_to(hod_dir))]
			and record["portfolio_cli"].get("resolved")
			and not page_errors
		) else "FAIL"
	except Exception as exc:  # noqa: BLE001
		import traceback
		record["error"] = f"{type(exc).__name__}: {exc}"
		record["traceback"] = traceback.format_exc()[-1200:]
		record["result"] = "FAIL"
	finally:
		_close_journey_page(page)
		_restore_tasks(backup, [hod_dir, nd_dir])
	return record


def journey_flujo_dialog_cycle(browser: Any, server: WsServer, binary: Path, hod_dir: Path, nd_dir: Path,
                               hod_id: str, nd_id: str, work_root: Path) -> dict[str, Any]:
	"""AC3 cycle: ND-101 -> HOD-101 through the Flujo Vincular dialog is refused."""
	backup = _backup_tasks(work_root, [hod_dir, nd_dir], "cycle-dialog")
	page_errors: list[str] = []
	page = _new_journey_page(browser, server)
	page.on("pageerror", lambda exc: page_errors.append(str(exc)))
	record: dict[str, Any] = {"page_errors": page_errors}
	try:
		dirs = [hod_dir, nd_dir]
		page.goto(server.address + "/projects/hod/board")
		page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
		page.wait_for_timeout(1100)
		_open_candidate_flujo(page)
		record["center_initial"] = _center_text(page)
		page.locator(f'[data-testid="studio-flow-node-{nd_id}"]').click(timeout=10000)
		page.wait_for_timeout(700)
		record["center_after_pick_nd"] = _center_text(page)
		page.locator('[data-testid="studio-flow-link-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-flow-link-dialog"]', timeout=15000)
		row = page.locator('[data-testid="studio-flow-link-task"]').filter(has_text=f"{hod_id} ·").first
		row.locator("input").check(timeout=10000)
		before = task_file_hashes(dirs)
		page.locator('[data-testid="studio-flow-link-save"]').click(timeout=10000)
		error_loc = page.locator('[data-testid="studio-flow-link-error"]')
		error_loc.wait_for(state="visible", timeout=20000)
		record["server_error"] = error_loc.inner_text(timeout=10000)
		after = task_file_hashes(dirs)
		record["dialog_stays_open"] = bool(
			page.locator('[data-testid="studio-flow-link-save"]').is_visible())
		record["cli_hod_dependencies"] = cli_dependencies(binary, hod_dir, hod_id)
		record["cli_nd_dependencies"] = cli_dependencies(binary, nd_dir, nd_id)
		record["changed_files"] = changed_files(before, after)
		page.keyboard.press("Escape")
		page.wait_for_selector('[data-testid="studio-flow-link-dialog"]', state="hidden", timeout=10000)
		record["url_after_close"] = page.url
		record["center_after_close"] = _center_text(page)
		record["result"] = "PASS" if (
			nd_id in record["center_after_pick_nd"]
			and "cycle" in record["server_error"]
			and record["dialog_stays_open"]
			and record["cli_hod_dependencies"] == [nd_id]
			and record["cli_nd_dependencies"] == []
			and record["changed_files"] == []
			and "/projects/hod/board" in record["url_after_close"]
			and nd_id in record["center_after_close"]
			and not page_errors
		) else "FAIL"
	except Exception as exc:  # noqa: BLE001
		import traceback
		record["error"] = f"{type(exc).__name__}: {exc}"
		record["traceback"] = traceback.format_exc()[-1200:]
		record["result"] = "FAIL"
	finally:
		_close_journey_page(page)
		_restore_tasks(backup, [hod_dir, nd_dir])
	return record


def journey_relaciones_cycle(browser: Any, server: WsServer, binary: Path, hod_dir: Path, nd_dir: Path,
                             hod_id: str, nd_id: str, work_root: Path) -> dict[str, Any]:
	"""AC3 cycle from the ND-101 Relaciones tab: server refusal, no mutation."""
	backup = _backup_tasks(work_root, [hod_dir, nd_dir], "cycle-relaciones")
	page_errors: list[str] = []
	page = _new_journey_page(browser, server)
	page.on("pageerror", lambda exc: page_errors.append(str(exc)))
	record: dict[str, Any] = {"page_errors": page_errors}
	try:
		dirs = [hod_dir, nd_dir]
		page.goto(server.address + "/projects/nd/board")
		page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
		page.wait_for_timeout(1100)
		_open_candidate_relaciones(page, nd_id)
		dep_box = page.locator(f'[data-testid="studio-relation-dep-{hod_id}"]')
		record["initial_checked"] = bool(dep_box.is_checked())
		dep_box.check(timeout=15000)
		before = task_file_hashes(dirs)
		page.locator('[data-testid="studio-task-save"]').click(timeout=10000)
		alert = page.get_by_role("alert").first
		alert.wait_for(state="visible", timeout=20000)
		record["server_error"] = alert.inner_text(timeout=10000)
		after = task_file_hashes(dirs)
		record["panel_stays_open"] = bool(page.locator('[data-testid="studio-task-panel"]').is_visible())
		record["cli_nd_dependencies"] = cli_dependencies(binary, nd_dir, nd_id)
		record["cli_hod_dependencies"] = cli_dependencies(binary, hod_dir, hod_id)
		record["changed_files"] = changed_files(before, after)
		# Discard the unsaved form so the sheet closes without writing.
		page.locator('[data-testid="studio-task-discard"]').click(timeout=10000)
		page.wait_for_timeout(700)
		confirm = page.locator('[data-testid="task-discard-edits-confirm"]')
		if confirm.count() and confirm.first.is_visible():
			confirm.first.click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=20000)
		record["url_after_discard"] = page.url
		record["result"] = "PASS" if (
			record["initial_checked"] is False
			and "cycle" in record["server_error"]
			and record["panel_stays_open"]
			and record["cli_nd_dependencies"] == []
			and record["cli_hod_dependencies"] == [nd_id]
			and record["changed_files"] == []
			and not page_errors
		) else "FAIL"
	except Exception as exc:  # noqa: BLE001
		import traceback
		record["error"] = f"{type(exc).__name__}: {exc}"
		record["traceback"] = traceback.format_exc()[-1200:]
		record["result"] = "FAIL"
	finally:
		_close_journey_page(page)
		_restore_tasks(backup, [hod_dir, nd_dir])
	return record


def journey_flujo_dialog_positive(browser: Any, server: WsServer, binary: Path, hod_dir: Path, nd_dir: Path,
                                  hod_id: str, nd_id: str, other_id: str, work_root: Path) -> dict[str, Any]:
	"""Flujo Vincular positive save: add then remove a same-project dependency."""
	backup = _backup_tasks(work_root, [hod_dir, nd_dir], "dialog-positive")
	page_errors: list[str] = []
	page = _new_journey_page(browser, server)
	page.on("pageerror", lambda exc: page_errors.append(str(exc)))
	record: dict[str, Any] = {"page_errors": page_errors}
	try:
		dirs = [hod_dir, nd_dir]
		hod_file = find_task_file(hod_dir, hod_id)
		page.goto(server.address + "/projects/hod/board")
		page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
		page.wait_for_timeout(1100)
		_open_candidate_flujo(page)
		page.locator('[data-testid="studio-flow-link-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-flow-link-dialog"]', timeout=15000)
		record["nd_checked_on_open"] = bool(page.locator(f'[data-testid="studio-flow-link-task"]').filter(has_text=f"{nd_id} ·").first.locator("input").is_checked())
		before_add = task_file_hashes(dirs)
		page.locator('[data-testid="studio-flow-link-task"]').filter(has_text=f"{other_id} ·").first.locator("input").check(timeout=10000)
		_save_link_dialog(page)
		record["add"] = {
			"cli_hod_dependencies": cli_dependencies(binary, hod_dir, hod_id),
			"changed_files": changed_files(before_add, task_file_hashes(dirs)),
		}
		page.locator('[data-testid="studio-flow-link-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-flow-link-dialog"]', timeout=15000)
		before_remove = task_file_hashes(dirs)
		page.locator('[data-testid="studio-flow-link-task"]').filter(has_text=f"{other_id} ·").first.locator("input").uncheck(timeout=10000)
		_save_link_dialog(page)
		record["remove"] = {
			"cli_hod_dependencies": cli_dependencies(binary, hod_dir, hod_id),
			"changed_files": changed_files(before_remove, task_file_hashes(dirs)),
		}
		record["result"] = "PASS" if (
			record["nd_checked_on_open"] is True
			and record["add"]["cli_hod_dependencies"] == [nd_id, other_id]
			and record["add"]["changed_files"] == [str(hod_file.relative_to(hod_dir))]
			and record["remove"]["cli_hod_dependencies"] == [nd_id]
			and record["remove"]["changed_files"] == [str(hod_file.relative_to(hod_dir))]
			and not page_errors
		) else "FAIL"
	except Exception as exc:  # noqa: BLE001
		import traceback
		record["error"] = f"{type(exc).__name__}: {exc}"
		record["traceback"] = traceback.format_exc()[-1200:]
		record["result"] = "FAIL"
	finally:
		_close_journey_page(page)
		_restore_tasks(backup, [hod_dir, nd_dir])
	return record


def journey_ambiguous_duplicate(browser: Any, server: WsServer, binary: Path, hod_dir: Path, nd_dir: Path,
                                hod_id: str, nd_id: str, work_root: Path) -> dict[str, Any]:
	"""AC3 ambiguous destination: a duplicated ND-101 key refuses the save."""
	backup = _backup_tasks(work_root, [hod_dir, nd_dir], "ambiguous")
	page_errors: list[str] = []
	page = _new_journey_page(browser, server)
	page.on("pageerror", lambda exc: page_errors.append(str(exc)))
	record: dict[str, Any] = {"page_errors": page_errors}
	nd_file = find_task_file(nd_dir, nd_id)
	planted = nd_file.parent / "nd-101 - duplicado hdb318.md"
	try:
		dirs = [hod_dir, nd_dir]
		shutil.copy2(nd_file, planted)
		record["planted_file"] = str(planted.relative_to(nd_dir))
		page.goto(server.address + "/projects/hod/board")
		page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
		page.wait_for_timeout(1100)
		_open_candidate_flujo(page)
		page.locator('[data-testid="studio-flow-link-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-flow-link-dialog"]', timeout=15000)
		rows = page.locator('[data-testid="studio-flow-link-task"]').filter(has_text=f"{nd_id} ·")
		record["duplicate_rows"] = rows.count()
		before = task_file_hashes(dirs)
		page.locator('[data-testid="studio-flow-link-save"]').click(timeout=10000)
		error_loc = page.locator('[data-testid="studio-flow-link-error"]')
		error_loc.wait_for(state="visible", timeout=20000)
		record["server_error"] = error_loc.inner_text(timeout=10000)
		after = task_file_hashes(dirs)
		record["cli_hod_dependencies"] = cli_dependencies(binary, hod_dir, hod_id)
		record["changed_files"] = changed_files(before, after)
		page.keyboard.press("Escape")
		page.wait_for_selector('[data-testid="studio-flow-link-dialog"]', state="hidden", timeout=10000)
		record["result"] = "PASS" if (
			record["duplicate_rows"] == 2
			and "ambiguous" in record["server_error"]
			and record["cli_hod_dependencies"] == [nd_id]
			and record["changed_files"] == []
			and not page_errors
		) else "FAIL"
	except Exception as exc:  # noqa: BLE001
		import traceback
		record["error"] = f"{type(exc).__name__}: {exc}"
		record["traceback"] = traceback.format_exc()[-1200:]
		record["result"] = "FAIL"
	finally:
		if planted.exists():
			planted.unlink()
		_close_journey_page(page)
		_restore_tasks(backup, [hod_dir, nd_dir])
	return record


def journey_keyboard_preserve(browser: Any, server: WsServer, hod_id: str, nd_id: str, after_id: str) -> dict[str, Any]:
	"""AC3: keyboard traversal of the graph; project preserved on return."""
	page_errors: list[str] = []
	page = _new_journey_page(browser, server)
	page.on("pageerror", lambda exc: page_errors.append(str(exc)))
	record: dict[str, Any] = {"page_errors": page_errors, "steps": []}
	try:
		page.goto(server.address + "/projects/hod/board")
		page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
		page.wait_for_timeout(1100)
		_open_candidate_flujo(page)
		record["steps"].append({"step": "open-flow", "center": _center_text(page), "url": page.url})
		page.locator('[data-testid="studio-flow-link-open"]').focus(timeout=10000)
		record["steps"].append({"step": "focus-vincular", "active": _active_testid(page)})
		page.keyboard.press("Tab")
		record["steps"].append({"step": "tab-1", "active": _active_testid(page)})
		page.keyboard.press("Tab")
		record["steps"].append({"step": "tab-2", "active": _active_testid(page)})
		page.keyboard.press("Tab")
		record["steps"].append({"step": "tab-3", "active": _active_testid(page)})
		page.keyboard.press("Shift+Tab")
		record["steps"].append({"step": "shift-tab", "active": _active_testid(page)})
		page.keyboard.press("Enter")
		page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=20000)
		page.wait_for_timeout(900)
		record["steps"].append({"step": "enter-center-opens-hod", "url": page.url,
		                        "heading": page.locator('[data-testid="studio-task-panel"]').inner_text(timeout=10000)[:80]})
		page.keyboard.press("Escape")
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=20000)
		page.wait_for_timeout(700)
		record["steps"].append({"step": "escape-closes", "active": _active_testid(page), "url": page.url,
		                        "center": _center_text(page)})
		# Walk to the requirement node and into its own project sheet.
		page.keyboard.press("Shift+Tab")
		record["steps"].append({"step": "shift-tab-to-prev", "active": _active_testid(page)})
		page.keyboard.press("Enter")
		page.wait_for_timeout(700)
		record["steps"].append({"step": "enter-prev-refocus", "active": _active_testid(page),
		                        "center": _center_text(page)})
		page.keyboard.press("Enter")
		page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=20000)
		page.wait_for_timeout(900)
		record["steps"].append({"step": "enter-nd-center-opens-nd", "url": page.url,
		                        "heading": page.locator('[data-testid="studio-task-panel"]').inner_text(timeout=10000)[:80]})
		page.locator('[data-testid="studio-task-close"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=20000)
		record["steps"].append({"step": "close-nd-panel", "url": page.url})
		page.go_back()
		page.wait_for_url("**/projects/hod/board*", timeout=20000)
		page.wait_for_timeout(1100)
		record["steps"].append({"step": "back-to-hod", "url": page.url,
		                        "title": page.locator("h1").first.inner_text(timeout=10000)})
		by_step = {s["step"]: s for s in record["steps"]}
		record["result"] = "PASS" if (
			hod_id in record["steps"][0]["center"]
			and by_step["tab-1"]["active"] == f"studio-flow-node-{nd_id}"
			and by_step["tab-2"]["active"] == "studio-flow-node-center"
			and by_step["tab-3"]["active"] == f"studio-flow-node-{after_id}"
			and by_step["shift-tab"]["active"] == "studio-flow-node-center"
			and "/projects/hod/board" in by_step["enter-center-opens-hod"]["url"]
			and hod_id in by_step["enter-center-opens-hod"]["heading"]
			and by_step["escape-closes"]["active"] == "studio-flow-node-center"
			and "/projects/hod/board" in by_step["escape-closes"]["url"]
			and by_step["shift-tab-to-prev"]["active"] == f"studio-flow-node-{nd_id}"
			and nd_id in by_step["enter-prev-refocus"]["center"]
			and by_step["enter-prev-refocus"]["active"] == "studio-flow-node-center"
			and "/projects/nd/" in by_step["enter-nd-center-opens-nd"]["url"]
			and nd_id in by_step["enter-nd-center-opens-nd"]["heading"]
			and "/projects/nd/" in by_step["close-nd-panel"]["url"]
			and "/projects/hod/board" in by_step["back-to-hod"]["url"]
			and not page_errors
		) else "FAIL"
	except Exception as exc:  # noqa: BLE001
		import traceback
		record["error"] = f"{type(exc).__name__}: {exc}"
		record["traceback"] = traceback.format_exc()[-1600:]
		record["result"] = "FAIL"
	finally:
		_close_journey_page(page)
	return record


def api_negatives(server: WsServer, binary: Path, hod_dir: Path, nd_dir: Path,
                  hod_id: str, nd_id: str) -> dict[str, Any]:
	"""Direct API refusals: cycle, ambiguous bare number, missing destination."""
	out: dict[str, Any] = {}
	dirs = [hod_dir, nd_dir]

	def attempt(name: str, slug: str, task_id: str, dependencies: list[str]) -> None:
		before = task_file_hashes(dirs)
		current = api_task(server, slug, task_id)
		status, payload = _http_json(
			"PUT", f"{server.address}/projects/{slug}/api/tasks/{task_id}",
			{"dependencies": dependencies, "expectedRevision": current.get("revision")},
		)
		after = task_file_hashes(dirs)
		message = ""
		if isinstance(payload, dict):
			message = str(payload.get("error") or payload.get("message") or "")
		out[name] = {
			"status": status, "message": message, "payload": payload,
			"changed_files": changed_files(before, after),
			"cli_hod_dependencies": cli_dependencies(binary, hod_dir, hod_id),
			"cli_nd_dependencies": cli_dependencies(binary, nd_dir, nd_id),
			"rejected_without_mutation": bool(status >= 400 and changed_files(before, after) == []),
		}

	attempt("cycle_nd_to_hod", "nd", nd_id, [hod_id])
	attempt("ambiguous_bare_number", "hod", hod_id, ["101"])
	attempt("missing_destination", "hod", hod_id, ["ND-999"])
	out["_all_rejected"] = all(
		entry.get("rejected_without_mutation") for key, entry in out.items() if not key.startswith("_")
	)
	return out


EXCEPTIONS: list[dict[str, Any]] = [
	{
		"id": "EXC-318-0",
		"region": "relaciones titulo/meta (heredada de HDB-314/317)",
		"cause": "presentacion/autoridad: el producto no almacena un contador de revisiones; la hoja muestra «Revision <sha256[:8]>» con la huella real del fichero frente al «Revision 1» del prototipo (pildora mas ancha). Coste medido en el grupo titulo.",
		"scope": "solo el texto de la pildora de revision; medido en el grupo titulo de relaciones",
	},
	{
		"id": "EXC-318-1",
		"region": "flujo nodos (los tres tamanos)",
		"cause": "dato: los estados configurados de Rust son Pendiente/En curso/Terminada frente al «Por hacer» del prototipo; el nodo posterior es la subtarea HOD-104.1 (esquema punteado de Rust, mapa HDB-308) frente al plano HOD-116 del prototipo, y el avatar de Unai no replica el tinte por indice de la lista people del prototipo (diferencia maxima de canal 15, bajo el umbral de conteo). El desplazamiento vertical de 1 px de los encabezados de lista y la primera fila en flujo-1440 (encabezados 1511 + 1496 px y primera fila independiente 1200 + 1270 px; 5477 px antes de la correccion) quedo corregido por el parche 0065 (titulares a 16 px con el interlineado heredado 1.48, como el h3 del prototipo): tras la correccion los rects de encabezados y botones coinciden con el prototipo (0,00 px) y listas_independientes mide 0 en flujo-1440. El resto de listas_vinculadas a 1440 (1278 px) es el boton de la tercera posicion por el mismo dato (HOD-104.1 frente a HOD-116 con el mismo titulo; 1236 px) mas un residual de 42 px en la primera fila. La forma, el texto de titulo/asignado y la ruta son los reales.",
		"scope": "solo el texto de estado dentro de los nodos de ruta, la clave del nodo posterior y el boton de la tercera posicion de la lista vinculada (mismo dato); medido en element_slices nodo_previo/nodo_centro/nodo_posterior/listas_vinculadas",
	},
	{
		"id": "EXC-318-2",
		"region": "relaciones documentos (los tres tamanos)",
		"cause": "dato: los ids de documento/decisión de Rust son formas slug (doc-1, decision-1) frente a las claves con prefijo del prototipo (HOD-DOC-1, HOD-ADR-4, HOD-DOC-5), y el orden fusionado es por fecha e id frente a la secuencia global de la semilla del prototipo; a 390 el campo mide menos porque las etiquetas cortas envuelven menos lineas (18,81 px en el borde inferior del fieldset).",
		"scope": "solo las etiquetas de la lista Documentos y decisiones; medido en el grupo documentos",
	},
	{
		"id": "EXC-318-3",
		"region": "relaciones depende (lista desplazable)",
		"cause": "dato: la subtarea HOD-104.1 se ordena entre HOD-104 y HOD-105 en el corpus real; el prototipo lista el plano HOD-105 en esa posicion. La fila visible en ese hueco difiere por ese orden de ids real (1364 px en relaciones-1440 y relaciones-1280, tras descontar la presentacion de EXC-318-6; a 390 esa fila no esta entre las visibles del campo desplazable y el grupo depende mide 0).",
		"scope": "solo la fila cuarta visible del fieldset Depende de (orden real del corpus); medido en el grupo depende tras la correccion de EXC-318-6",
	},
	{
		"id": "EXC-318-4",
		"region": "relaciones tarea principal",
		"cause": "presentacion/autoridad: el selector de tarea principal se muestra deshabilitado con el valor actual. Rust no edita el padre de una tarea existente por el payload de edicion (los ids punteados de subtarea codifican el padre y la presentacion clasica lo muestra en solo lectura); cambiarlo aqui seria un control simulado.",
		"scope": "solo la interactividad del select Tarea principal; su caja y valor coinciden con el prototipo (Sin principal en HOD-101)",
	},
	{
		"id": "EXC-318-5",
		"region": "flujo listas bajo el pliegue y relaciones bajo el pliegue",
		"cause": "alcance: el contenido bajo el pliegue desplazable (resto de la lista de trabajo independiente, el textarea de referencias a 1440x900 y el control Adjuntar archivo local del prototipo, sin endpoint de adjuntos de tarea en Rust — la subida de archivos es del expediente R9-11) queda fuera de la region entregada y declarado, no comparado.",
		"scope": "solo lo no capturado por el pliegue; los controles inventariados en control_inventory lo registran por caso",
	},
	{
		"id": "EXC-318-6",
		"region": "relaciones depende/documentos (leyendas de fieldset)",
		"cause": "presentacion (corregida por el parche 0065): el preflight del bundle pone padding 0 a todo elemento, asi que la leyenda de los fieldsets quedaba sin la sangria del UA que el prototipo conserva (2 px a la izquierda: x494 frente a x496 a 1440 y x28 frente a x30 a 390), y su interlineado era 19 px frente al 1.48 heredado del prototipo, lo que a 390 desplazaba ademas las primeras filas. Antes de la correccion ese desplazamiento media 1371 px en depende a 1440/1280 (2735 -> 1364) y 3672 px a 390 (3672 -> 0); en documentos, 1083 px a 1440 (7523 -> 6440) y 1251 px a 390 (6579 -> 5328). Tras restaurar padding-inline 2px y el interlineado heredado en la leyenda, el grupo depende mide exactamente el dato de EXC-318-3 y 0 a 390.",
		"scope": "solo la sangria e interlineado de las leyendas de los fieldsets Depende de y Documentos y decisiones y su efecto en las primeras filas; corregido por 0065, sin residual medido",
	},
]


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-318" not in line]
	return "\n".join(lines)


def default_binary() -> Path | None:
	return _default_binary_308()


def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB318 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB318 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB318 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb318-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-318",
		"alcance": "R9-09 flujo de dependencias navegable y pestana Relaciones como editor de vinculos entre proyectos (HOD-101 <-> ND-101), reusando la resolucion del servidor Rust",
		"metodo": {
			"regions": "flujo: board surface x=[234,W) desktop, full mobile; relaciones: sheet crop x=[W-980,W) desktop, x=[0,W) mobile, y=[0,H) with Relaciones active",
			"bands": "cut at DOM landmarks measured on the locally rendered prototype (same Chromium)",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype, tolerance 4px desktop / 6px mobile",
			"flats": f"median RGB patches within +/-{FLAT_TOLERANCE} per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel; every write re-read on disk (sha256 of every task file, frontmatter field diff), by CLI (task view/explain) and portfolio CLI across sources; cycle and ambiguous negatives prove the real server refusal with zero changed files",
			"seed_completion": "HOD-101 -> ND-101 established via candidate API before captures (see seed_completion records); behavioural proof is the Relaciones unlink/relink journey",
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
	seed_completion: dict[str, Any] = {}
	candidate_styles: dict[str, Any] = {}
	try:
		visual_rows, manifest = load_visual(kit_root)
		kit_check = verify_references(kit_root, manifest)
		manifest_doc = {
			"visual_rows": len(visual_rows),
			"unique_references": len(manifest),
			"r9_09_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-09"),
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
		nd_allocated = allocated.get(REQUIREMENT_SEED_KEY)
		after_allocated = allocated.get("HOD-116")
		other_allocated = allocated.get("HOD-102")
		pk_allocated = allocated.get("PK-101")
		if not detail_allocated or not nd_allocated or not after_allocated or not other_allocated or not pk_allocated:
			integrity_failures.append(f"seed allocation missing detail={detail_allocated} nd={nd_allocated} after={after_allocated} other={other_allocated}")
		hod_dir_rel = id_map["projects"]["HOD"]["dir"]
		nd_dir_rel = id_map["projects"]["ND"]["dir"]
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
				hod_dir1 = copy1 / hod_dir_rel
				nd_dir1 = copy1 / nd_dir_rel
				cli_run1 = compare_cli_to_seed(id_map["tasks"], Path(binary), copy1, seed_data)
				if cli_run1["mismatches"]:
					integrity_failures.append(f"run1 CLI/seed mismatches: {cli_run1['mismatches'][:4]}")
				seed_completion["run1"] = seed_complete_link(server1, Path(binary), {"hod": hod_dir1, "nd": nd_dir1, "pk": copy1 / id_map["projects"]["PK"]["dir"]}, [("hod", detail_allocated, [nd_allocated]), ("hod", other_allocated, [pk_allocated])])
				if not seed_completion["run1"]["ok"]:
					integrity_failures.append(f"run1 seed completion failed: {seed_completion['run1']}")
				run1_cases = capture_cases(browser, server1, kit_root, proto, runs_dir, "run1", detail_allocated)
				styles_ctx = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
				                                 timezone_id="Europe/Madrid", color_scheme="light")
				styles_ctx.add_init_script("try { localStorage.setItem('hodei.studioNavigation', 'on'); } catch (e) {}")
				spage = styles_ctx.new_page()
				spage.goto(server1.address + "/projects/hod/board")
				spage.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
				spage.wait_for_timeout(900)
				_open_candidate_flujo(spage)
				candidate_styles = h317.style_probe(spage, CAND_STYLE_SELECTORS)
				spage.goto(server1.address + "/projects/hod/board")
				spage.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
				spage.wait_for_timeout(900)
				_open_candidate_relaciones(spage, detail_allocated)
				candidate_styles.update(h317.style_probe(spage, CAND_STYLE_SELECTORS))
				styles_ctx.close()
				journeys = {
					"relaciones_link": journey_relaciones_link(browser, server1, Path(binary), hod_dir1, nd_dir1, detail_allocated, nd_allocated, work_root),
					"flujo_dialog_cycle": journey_flujo_dialog_cycle(browser, server1, Path(binary), hod_dir1, nd_dir1, detail_allocated, nd_allocated, work_root),
					"relaciones_cycle": journey_relaciones_cycle(browser, server1, Path(binary), hod_dir1, nd_dir1, detail_allocated, nd_allocated, work_root),
					"flujo_dialog_positive": journey_flujo_dialog_positive(browser, server1, Path(binary), hod_dir1, nd_dir1, detail_allocated, nd_allocated, other_allocated, work_root),
					"ambiguous_duplicate": journey_ambiguous_duplicate(browser, server1, Path(binary), hod_dir1, nd_dir1, detail_allocated, nd_allocated, work_root),
					"keyboard_preserve": journey_keyboard_preserve(browser, server1, detail_allocated, nd_allocated, after_allocated),
				}
				negatives_api = api_negatives(server1, Path(binary), hod_dir1, nd_dir1, detail_allocated, nd_allocated)
			server1.stop()
			copy2 = work_root / "run2-seed"
			shutil.copytree(master, copy2)
			server2 = WsServer(Path(binary), copy2, work_root / "run2-server.log", "/api/workspace")
			if not server2.ready():
				integrity_failures.append("run2 server did not become ready")
			else:
				hod_dir2 = copy2 / hod_dir_rel
				nd_dir2 = copy2 / nd_dir_rel
				cli_run2 = compare_cli_to_seed(id_map["tasks"], Path(binary), copy2, seed_data)
				if cli_run2["mismatches"]:
					integrity_failures.append(f"run2 CLI/seed mismatches: {cli_run2['mismatches'][:4]}")
				seed_completion["run2"] = seed_complete_link(server2, Path(binary), {"hod": hod_dir2, "nd": nd_dir2, "pk": copy2 / id_map["projects"]["PK"]["dir"]}, [("hod", detail_allocated, [nd_allocated]), ("hod", other_allocated, [pk_allocated])])
				if not seed_completion["run2"]["ok"]:
					integrity_failures.append(f"run2 seed completion failed: {seed_completion['run2']}")
				run2_cases = capture_cases(browser, server2, kit_root, proto, runs_dir, "run2", detail_allocated)
			server2.stop()
			browser.close()
			for case in run1_cases:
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
				"prototype_styles_1440": proto["styles_1440"],
				"candidate_styles_1440": candidate_styles,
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
		receipt["negatives_api"] = negatives_api
		receipt["seed_completion"] = seed_completion
		receipt["seed_cli"] = {"run1": {k: cli_run1.get(k) for k in ("checked", "mismatches") if k in cli_run1},
		                       "run2": {k: cli_run2.get(k) for k in ("checked", "mismatches") if k in cli_run2}}
		journey_failures = [name for name, entry in journeys.items() if entry.get("result") != "PASS"]
		if journey_failures:
			integrity_failures.append(f"journey failures: {journey_failures}")
		if not negatives_api.get("_all_rejected"):
			integrity_failures.append(f"api negatives not all rejected: {negatives_api.get('_all_rejected')}")
		receipt["exceptions"] = EXCEPTIONS
		receipt["not_run"] = [
			"lector de pantalla real (sin SR en el entorno; evidencia de foco/teclado/ARIA en el recorrido keyboard_preserve; la pintura del anillo de foco no se aserta, solo document.activeElement: el recorrido de teclado afirma la identidad del elemento con foco, no el anillo visible)",
			"vinculo cruzado desde CLI/MCP de un solo proyecto: el corpus de validacion es el del workspace servido; CLI en un directorio de proyecto sigue resolviendo solo dentro de ese proyecto (declarado en el README)",
			"adjuntar archivo local desde Relaciones: sin endpoint de adjuntos de tarea (expediente R9-11); no simulado",
			"propuestas: reservado a R9-20; Ir al agente declara R9-18 sin salir del flujo",
		]
		receipt["risks"] = [
			"El veredicto numerico se lee junto a element_slices: cualquier exceso sobre el 1% queda descompuesto por elemento y las excepciones acotan su causa medida (dato vs presentacion); la revision independiente debe aceptar o rechazar cada excepcion.",
			"La elegibilidad cuenta la dependencia cruzada como oculta y nunca nombra el bloqueante: en un solo proyecto la CLI da el conteo (hiddenOrMissingDependencies=1 en HOD-101) sin nombrar a ND-101, y ni el portfolio la resuelve como bloqueante (la entrada persistida de HOD-101 lleva la dependencia en estado not-in-authorized-slice, transitiveBlockerKeys=[] y transitiveUnknownCount=1; ambos extremos aparecen como entradas, pero el enlace no se resuelve como bloqueante). El criterio «explicacion de elegibilidad por CLI» queda asi parcialmente cumplido; declarado en el README con la evidencia de explain de ambos extremos.",
			"El corpus del flujo se carga de los endpoints de cada proyecto: un proyecto ilegible aporta cero tareas en vez de fallar la vista (declarado en fetchRelationCorpus).",
		]
		product_pass = bool(
			counts_ok
			and detail_allocated and nd_allocated
			and seed_completion.get("run1", {}).get("ok") and seed_completion.get("run2", {}).get("ok")
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run1_cases)
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2_cases)
			and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
			and not journey_failures
			and negatives_api.get("_all_rejected")
		)
		receipt["verdict"] = "PASS" if product_pass else "FAIL"
		receipt["verdict_detail"] = (
			"flujo and relaciones regions within R9-09 tolerances, link journeys and negatives pass"
			if product_pass else
			"a region diverges from Studio or a journey/negative failed; see visual cases, element_slices, journeys and exceptions"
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
		print(f"HDB318 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	for name, entry in journeys.items():
		print(f"HDB318 journey {name}: {entry.get('result')}")
	print(f"HDB318 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB318 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB318 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region + slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB318-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-318", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb318-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/flujo-1440.png"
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

		with tempfile.TemporaryDirectory(prefix="hdb318-region-") as tmp:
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
			ok_same = region_compare318("flujo", ref_p, same_p, (0, 0, 400, 200))
			ok_shift = region_compare318("flujo", ref_p, shifted_p, (0, 0, 400, 200))
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			rect = {"x": 20, "y": 20, "w": 40, "h": 20}
			proto_land = {"center_node": rect, "prev_nodes": [], "after_nodes": [], "ruta": None,
			              "pathgrid": None, "reason": None, "vincular": None, "agent": None,
			              "label_prev": None, "label_center": None, "label_after": None,
			              "linked_head": None, "linked_buttons": [], "indep_head": None,
			              "indep_buttons": [], "topbar": None, "titulo": None, "tabs": None, "resumen": None}
			ok_sliced = region_compare318("flujo", ref_p, sliced_p, (0, 0, 400, 200), None, proto_land, dict(proto_land))
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-center", groups.get("nodo_centro", {}).get("pixels_over") == 800, str(groups.get("nodo_centro", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB318-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB318-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB318-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB318-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB318-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB318-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	for run in ("run1", "run2"):
		cases = receipt.get("visual", {}).get(run, [])
		print(f"HDB318-VERIFY {run} cases: {len(cases)}")
		if len(cases) != 6:
			return 1
	print(f"HDB318-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-09 flow and relations harness and receipt (HDB-318).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB318_KIT", "/tmp/muse-r9-PeScm1")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-318")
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


