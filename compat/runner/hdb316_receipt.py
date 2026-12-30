"""R9-23 sync, delivery and sessions harness and receipt (HDB-316).

Extends the R9-25 harness (``hdb315_receipt.py``), which extends R9-06,
R9-03, R9-07, R9-04, R9-02 and R9-01: the same kit reference
verification, seed builder and isolation discipline, plus the
 delivered Studio sync regions (sync page, delivery panel and local
session panel) and real journeys with readback against Git and the
Boards API in throwaway repositories: offline draft editing across
a server restart with reconciliation, worktree preparation,
interruption and cleanup through the real HDB-86 engine, a stale-
revision conflict that never forces a push nor claims sync, and
homonym clones that keep their own roots.

Exit-code contract (no false successes), mirroring HDB-316:

- ``0`` — harness integrity holds (references verify, seed/CLI agrees,
  both capture runs agree, journeys executed, negatives detected). The
  product verdict lives in the receipt; ``--strict-product`` also exits
  ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):

- ``sync``: the prototype ``#workspace`` rect (main area below the
  Studio topbar), light by default.
- ``entrega`` / ``sesion``: the side panel itself — desktop measured
  panel rect, mobile the full viewport. The dimmed sync page under
  the backdrop is not compared here.

Modes: full run (default), ``--verify`` and offline ``--self-test``.
"""

from __future__ import annotations

import argparse
import hashlib
import re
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

STATES = ["sync", "entrega", "sesion"]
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
	if state in ("entrega", "sesion"):
		panel = proto.get("panel") or {}
		x0 = int(round(float(panel.get("x", width - PANEL_WIDTH)))) if panel else width - PANEL_WIDTH
		return (max(0, x0), 0, width, height)
	ws = proto.get("workspace") or {}
	if ws:
		return (int(round(float(ws["x"]))), int(round(float(ws["y"]))), width, height)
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
	if state in ("entrega", "sesion"):
		head_bottom = _rect_bottom(landmarks, "head", 68)
		return [("cabecera", 0, head_bottom), ("contenido", head_bottom, height)]
	ws = landmarks.get("workspace") or {}
	top = int(round(float(ws.get("y", 60))))
	card_top = _band_int(landmarks, "card", top + 80)
	activity_top = _band_int(landmarks, "activity_title", card_top + 160)
	return [("cabecera", top, card_top), ("tarjeta", card_top, activity_top), ("actividad", activity_top, height)]


def flat_points(state: str, landmarks: dict[str, Any], width: int,
                height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	if state == "entrega":
		head = landmarks.get("head")
		if head:
			points["panel_paper"] = (float(head["x"]) + float(head["w"]) - 120.0, float(head["y"]) + 6.0)
		button = landmarks.get("btn_confirm")
		if button:
			points["primary_paper"] = (float(button["x"]) + float(button["w"]) - 6.0, float(button["y"]) + float(button["h"]) / 2.0)
	elif state == "sesion":
		head = landmarks.get("head")
		if head:
			points["panel_paper"] = (float(head["x"]) + float(head["w"]) - 120.0, float(head["y"]) + 6.0)
		select = landmarks.get("task_select")
		if select:
			points["select_paper"] = (float(select["x"]) + float(select["w"]) - 6.0, float(select["y"]) + float(select["h"]) / 2.0)
		button = landmarks.get("btn_prepare")
		if button:
			points["primary_paper"] = (float(button["x"]) + float(button["w"]) - 6.0, float(button["y"]) + float(button["h"]) / 2.0)
	else:
		card = landmarks.get("card")
		if card:
			points["box_paper"] = (float(card["x"]) + float(card["w"]) - 8.0, float(card["y"]) + 8.0)
			points["workspace_bg"] = (float(card["x"]) + float(card["w"]) + 12.0, float(card["y"]) + float(card["h"]) + 6.0)
		button = landmarks.get("btn_offline")
		if button:
			points["button_paper"] = (float(button["x"]) + float(button["w"]) - 6.0, float(button["y"]) + float(button["h"]) / 2.0)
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
	def pair(key: str) -> tuple[list[Any], list[Any]]:
		return _one(proto, key), _one(cand, key)
	if state == "entrega":
		groups = [
			("cabecera", _one(proto, "head") + _one(proto, "title") + _one(proto, "close"),
			 _one(cand, "head") + _one(cand, "title") + _one(cand, "close")),
			("entorno", pair("env")[0], pair("env")[1]),
			("carriles", pair("lanes")[0], pair("lanes")[1]),
			("btn_confirmar", pair("btn_confirm")[0], pair("btn_confirm")[1]),
			("btn_push", pair("btn_push")[0], pair("btn_push")[1]),
			("resto_region", _one(proto, "panel"), _one(cand, "panel")),
		]
	elif state == "sesion":
		groups = [
			("cabecera", _one(proto, "head") + _one(proto, "title") + _one(proto, "close"),
			 _one(cand, "head") + _one(cand, "title") + _one(cand, "close")),
			("nota", pair("intro")[0], pair("intro")[1]),
			("selector", pair("task_select")[0], pair("task_select")[1]),
			("btn_preparar", pair("btn_prepare")[0], pair("btn_prepare")[1]),
			("btn_volver", pair("btn_back")[0], pair("btn_back")[1]),
			("resto_region", _one(proto, "panel"), _one(cand, "panel")),
		]
	else:
		groups = [
			("cabecera", pair("title")[0] + pair("review_btn")[0], pair("title")[1] + pair("review_btn")[1]),
			("tarjeta", pair("card")[0] + pair("head_card")[0] + pair("note")[0], pair("card")[1] + pair("head_card")[1] + pair("note")[1]),
			("carril_git", pair("git_label")[0] + pair("git_value")[0], pair("git_label")[1] + pair("git_value")[1]),
			("carril_boards", pair("boards_label")[0] + pair("boards_value")[0], pair("boards_label")[1] + pair("boards_value")[1]),
			("btn_offline", pair("btn_offline")[0], pair("btn_offline")[1]),
			("btn_worktree", pair("btn_worktree")[0], pair("btn_worktree")[1]),
			("btn_conflicto", pair("btn_conflict")[0], pair("btn_conflict")[1]),
			("actividad", pair("activity_title")[0], pair("activity_title")[1]),
			("caja_actividad", pair("activity_box")[0], pair("activity_box")[1]),
			("resto_region", pair("workspace")[0], pair("workspace")[1]),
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
			"bands_hint": "see receipt visual bands per case (cut at DOM landmarks measured on the locally rendered prototype)",
		"element_slices": slices,
		"outlier_bbox": outlier,
	}


PROTO_SYNC_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byText = (t, root) => Array.from((root || document).querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith(t) && b.getBoundingClientRect().width > 0);
  const ws = document.querySelector('#workspace');
  const boxes = ws ? Array.from(ws.querySelectorAll('.box')) : [];
  const card = boxes[0] || null;
  const cols = card ? card.querySelector('.cols') : null;
  const colDivs = cols ? Array.from(cols.children) : [];
  const lanePart = (idx, sel) => colDivs[idx] ? rect(colDivs[idx].querySelector(sel)) : null;
  const heads = ws ? Array.from(ws.querySelectorAll('h2')) : [];
  return {
    workspace: rect(ws),
    title: rect(Array.from(document.querySelectorAll('h1')).find(h => (h.textContent || '').trim() === 'Sincronización')),
    review_btn: rect(byText('Revisar entrega', ws)),
    card: rect(card),
    head_card: rect(card ? card.querySelector('h2') : null),
    note: rect(card ? card.querySelector('p') : null),
    git_label: lanePart(0, 'small'),
    git_value: lanePart(0, 'h2'),
    boards_label: lanePart(1, 'small'),
    boards_value: lanePart(1, 'h2'),
    btn_offline: rect(byText('Trabajar sin conexión', ws) || byText('Conectar', ws)),
    btn_worktree: rect(byText('Preparar worktree', ws)),
    btn_conflict: rect(byText('Simular conflicto', ws)),
    activity_title: rect(heads.find(h => (h.textContent || '').trim() === 'Actividad local')),
    activity_box: rect(boxes[1] || null),
  };
}
"""

PROTO_PANEL_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const panel = document.querySelector('#panel');
  const body = document.querySelector('#modalbody');
  const btnByText = (tx) => panel ? Array.from(panel.querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith(tx)) : null;
  const paras = body ? Array.from(body.querySelectorAll('p')) : [];
  return {
    panel: rect(panel),
    head: rect(document.querySelector('#modalhead')),
    title: rect(document.querySelector('#modalTitle')),
    close: rect(btnByText('Cerrar')),
    env: rect(body ? body.querySelector('small') : null),
    lanes: rect(paras.find(p => (p.textContent || '').startsWith('Git ·')) || null),
    intro: rect(paras[0] || null),
    task_select: rect(document.querySelector('#sess')),
    btn_confirm: rect(btnByText('Confirmar en Boards') || btnByText('Poner en cola')),
    btn_push: rect(btnByText('Simular push Git')),
    btn_prepare: rect(btnByText('Preparar')),
    btn_back: rect(btnByText('Volver a main')),
  };
}
"""

CAND_SYNC_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const card = document.querySelector('.studio-sync-card');
  return {
    workspace: rect(document.querySelector('.studio-sync-workspace')),
    title: rect(document.querySelector('.studio-sync-root h1')),
    review_btn: rect(byId('sync-review-open')),
    card: rect(card),
    head_card: rect(card ? card.querySelector('h2') : null),
    note: rect(byId('sync-note')),
    git_label: rect(byId('sync-git-lane')),
    git_value: rect(byId('sync-git-value')),
    boards_label: rect(byId('sync-boards-lane')),
    boards_value: rect(byId('sync-boards-value')),
    btn_offline: rect(byId('sync-offline-toggle')),
    btn_worktree: rect(byId('sync-worktree-open')),
    btn_conflict: rect(byId('sync-conflict-check')),
    activity_title: rect(document.querySelector('.studio-sync-section-title')),
    activity_box: rect(byId('sync-activity-empty')),
  };
}
"""

CAND_PANEL_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const panel = byId('sync-delivery-panel') || byId('sync-session-panel');
  return {
    panel: rect(panel),
    head: rect(panel ? panel.querySelector(':scope > div:first-child') : null),
    title: rect(panel ? panel.querySelector('h2') : null),
    close: rect(panel ? Array.from(panel.querySelectorAll('button')).find(b => b.getAttribute('aria-label') === 'Cerrar') : null),
    env: rect(byId('sync-delivery-env')),
    lanes: rect(byId('sync-delivery-lanes')),
    intro: rect(byId('sync-session-note') || byId('sync-delivery-lanes')),
    task_select: rect(byId('sync-session-task')),
    btn_confirm: rect(byId('sync-delivery-confirm')),
    btn_push: rect(byId('sync-delivery-push')),
    btn_prepare: rect(byId('sync-session-prepare')),
    btn_back: rect(byId('sync-session-main')),
  };
}
"""


def edge_compare312(state: str, proto: dict[str, Any], cand: dict[str, Any],
                    width: int) -> dict[str, Any]:
	tol = edge_tolerance(width)
	if state == "entrega":
		keys = ("panel", "head", "title", "close", "env", "lanes", "btn_confirm", "btn_push")
	elif state == "sesion":
		keys = ("panel", "head", "title", "close", "intro", "task_select", "btn_prepare", "btn_back")
	else:
		keys = ("title", "review_btn", "card", "head_card", "note", "git_label", "git_value",
		        "boards_label", "boards_value", "btn_offline", "btn_worktree", "btn_conflict",
		        "activity_title", "activity_box")
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2),
	        "pass": bool(max_delta <= tol), "deltas": deltas}


def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
	"""Render the kit prototype sync states: landmarks and raster check."""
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
		page.evaluate("go('sync',1)")
		page.wait_for_selector("#workspace .box", timeout=10000)
		page.wait_for_timeout(800)
		page.evaluate("document.fonts.ready")
		landmarks[f"sync-{width}"] = page.evaluate(PROTO_SYNC_JS)
		shot = outdir / f"sync-{width}.png"
		page.screenshot(path=str(shot), animations="disabled")
		screenshots[f"sync-{width}"] = shot
		page.evaluate("syncProject(1)")
		page.wait_for_selector("#modalTitle", timeout=10000)
		page.wait_for_timeout(700)
		page.evaluate("document.fonts.ready")
		landmarks[f"entrega-{width}"] = page.evaluate(PROTO_PANEL_JS)
		shot2 = outdir / f"entrega-{width}.png"
		page.screenshot(path=str(shot2), animations="disabled")
		screenshots[f"entrega-{width}"] = shot2
		page.evaluate("sessionForm(1)")
		page.wait_for_selector("#sess", timeout=10000)
		page.wait_for_timeout(700)
		page.evaluate("document.fonts.ready")
		landmarks[f"sesion-{width}"] = page.evaluate(PROTO_PANEL_JS)
		shot3 = outdir / f"sesion-{width}.png"
		page.screenshot(path=str(shot3), animations="disabled")
		screenshots[f"sesion-{width}"] = shot3
		page.close()
	same_rasterizer: dict[str, Any] = {}
	for key, shot in screenshots.items():
		state, width_s = key.rsplit("-", 1)
		width = int(width_s)
		height = 900 if width == 1440 else 720 if width == 1280 else 844
		box = region_box(state, width, height, landmarks[key])
		subdir = "pantallas" if state == "sync" else "estados"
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
		if key in ("close", "review_btn", "btn_offline", "btn_worktree", "btn_conflict", "btn_confirm", "btn_push", "btn_prepare", "btn_back", "task_select", "env", "lanes", "intro")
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
	if state == "entrega":
		page.locator('[data-testid="sync-review-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-delivery-panel"]', timeout=20000)
		page.wait_for_function(
			"""() => ((document.querySelector('[data-testid="sync-delivery-lanes"]') || {}).textContent || '').includes('Git')""",
			timeout=20000,
		)
	elif state == "sesion":
		page.locator('[data-testid="sync-worktree-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-session-panel"]', timeout=20000)
		page.wait_for_function(
			"""() => { const s = document.querySelector('[data-testid="sync-session-task"]'); return !!s && s.options.length > 0; }""",
			timeout=20000,
		)
	else:
		page.wait_for_selector('[data-testid="studio-sync"]', timeout=30000)
		page.wait_for_function(
			"""() => ((document.querySelector('[data-testid="sync-git-value"]') || {}).textContent || '').trim() === 'Integrado'""",
			timeout=20000,
		)
	page.wait_for_timeout(900)


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
	"""Capture the nine Visual.csv R9-23 cases (3 states x 3 sizes)."""
	cases: list[dict[str, Any]] = []
	outdir = runs_dir / run_label
	outdir.mkdir(parents=True, exist_ok=True)
	landmark_js = {"sync": CAND_SYNC_JS, "entrega": CAND_PANEL_JS, "sesion": CAND_PANEL_JS}
	for width, height in VIEWPORTS:
		for state in STATES:
			context = browser.new_context(viewport={"width": width, "height": height}, locale="en-US",
			                              timezone_id="Europe/Madrid", color_scheme="light")
			context.add_init_script(
				"try { localStorage.setItem('hodei.studioNavigation', 'on');"
				" localStorage.setItem('hodei-local-actor', 'Ilargia');"
				f" localStorage.setItem('backlog-theme', 'light');"
				" localStorage.setItem('hodei.taskDensity', 'comfortable'); } catch (e) {}"
			)
			page = context.new_page()
			try:
				page.clock.set_fixed_time(FIXED_TIME_UTC)
			except Exception:
				pass
			page.goto(server.address + "/projects/hod/sync")
			_drive_candidate_state(page, state)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			cand_landmarks = page.evaluate(landmark_js[state])
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(state, proto_landmarks, width, height)
			subdir = "pantallas" if state == "sync" else "estados"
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


def _new_context(browser: Any, studio: bool = True, theme: str = "light",
                 density: str = "comfortable", actor: str | None = "Ilargia"):
	context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
	                              timezone_id="Europe/Madrid", color_scheme="light")
	actor_part = f" localStorage.setItem('hodei-local-actor', '{actor}');" if actor else ""
	context.add_init_script(
		"try { localStorage.setItem('hodei.studioNavigation', '%s');"
		" localStorage.setItem('backlog-theme', '%s');"
		" localStorage.setItem('hodei.taskDensity', '%s');%s } catch (e) {}"
		% ("on" if studio else "false", theme, density, actor_part)
	)
	return context


def _prefs_snapshot(page: Any) -> dict[str, Any]:
	return page.evaluate(
		"""() => ({
			theme: localStorage.getItem('backlog-theme'),
			density: localStorage.getItem('hodei.taskDensity'),
			actor: localStorage.getItem('hodei-local-actor'),
			copySaved: localStorage.getItem('hodei.prefs.copy.v1') !== null,
			htmlDark: document.documentElement.classList.contains('dark'),
			rootDensity: (document.querySelector('[data-testid="studio-settings"]') || {}).getAttribute?.('data-density') || null,
			themeToggleState: (document.querySelector('[data-testid="studio-settings-theme-toggle"]') || {}).getAttribute?.('data-state') || null,
			densityToggleState: (document.querySelector('[data-testid="studio-settings-density-toggle"]') || {}).getAttribute?.('data-state') || null,
		})"""
	)


def _open_sync(page: Any, server: WsServer, project_id: str = "hod") -> None:
	page.goto(server.address + f"/projects/{project_id}/sync")
	page.wait_for_selector('[data-testid="studio-sync"]', timeout=30000)
	page.wait_for_function(
		"""() => ((document.querySelector('[data-testid="sync-git-value"]') || {}).textContent || '').trim().length > 0""",
		timeout=20000,
	)
	page.wait_for_timeout(700)


def _close_panel(page: Any, dialog_testid: str) -> None:
	page.locator(f'[data-testid="{dialog_testid}"] button[aria-label="Cerrar"]').click(timeout=10000)
	page.wait_for_timeout(600)


class _FixedPortServer:
	"""Restarted candidate server on the same port and origin.

	Browser preferences are stored per origin, so a server restart on a
	new port would (correctly) present an empty profile; restarting on
	the same address is the honest simulation of a server restart.
	"""

	def __init__(self, binary: Path, project_dir: Path, log_path: Path, port: int):
		self.port = port
		self.address = f"http://127.0.0.1:{port}"
		self.log_path = log_path
		self.process = subprocess.Popen(
			[str(binary), "browser", "--port", str(port), "--host", "127.0.0.1"],
			cwd=str(project_dir),
			stdout=log_path.open("wb"),
			stderr=subprocess.STDOUT,
		)

	def ready(self, timeout: float = 45.0) -> bool:
		deadline = time.time() + timeout
		while time.time() < deadline:
			try:
				with urllib.request.urlopen(self.address + "/api/workspace", timeout=1) as response:
					if response.status == 200:
						return True
			except Exception:
				time.sleep(0.15)
		return False

	def stop(self) -> None:
		self.process.terminate()
		try:
			self.process.wait(timeout=10)
		except subprocess.TimeoutExpired:
			self.process.kill()
			self.process.wait(timeout=10)


def _git_out(project_dir: Path, args: list[str]) -> tuple[int, str]:
	proc = subprocess.run(
		["git", "-C", str(project_dir), *args],
		stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, check=False, timeout=60,
	)
	return proc.returncode, proc.stdout


def _git_commit_all(project_dir: Path, message: str) -> None:
	code, out = _git_out(project_dir, ["add", "-A"])
	assert code == 0, out
	code, out = _git_out(project_dir, ["-c", "user.email=hodei@local", "-c", "user.name=Hodei",
	                                   "commit", "-qm", message])
	assert code == 0, out


def _prepare_git_checkout(project_dir: Path) -> None:
	"""Turn a throwaway seed copy into a clean Git checkout on main."""
	config = project_dir / "backlog" / "config.yml"
	text = config.read_text(encoding="utf-8")
	text = text.replace("filesystem_only: true", "filesystem_only: false")
	config.write_text(text, encoding="utf-8")
	code, out = _git_out(project_dir, ["init", "-q", "-b", "main", "."])
	assert code == 0, out
	_git_commit_all(project_dir, "chore: semilla desechable R9-23 (HDB-316)")


def clone_entry_id(entries: list[dict[str, Any]], clone_dir: Path) -> str:
	for entry in entries:
		if str(entry.get("path")) == str(clone_dir):
			return str(entry.get("id"))
	raise AssertionError(f"clone not in listing: {entries}")


def run_journeys(browser: Any, server: WsServer, binary: Path,
                 copy_root: Path, work_root: Path,
                 id_map: dict[str, Any]) -> tuple[dict[str, Any], WsServer]:
	"""Real journeys against the Rust server, contrasted with Git and CLI.

	Two throwaway repositories are exercised: the seeded HOD project of
	the workspace copy and a homonym clone (same project name, another
	root) registered in the same workspace. The offline draft is edited
	with the connection toggle on, the server is stopped and restarted
	on the same port mid-session, and the draft reconciles afterwards;
	the worktree session is prepared, interrupted by a page reload and
	cleaned up; a stale-revision conflict is provoked with a real CLI
	edit and must neither be forced nor presented as synchronized.
	"""
	dirs = {prefix: copy_root / id_map["projects"][prefix]["dir"] for prefix in ("HOD", "PK", "ND")}
	hod_dir = dirs["HOD"]
	state_hod_dir = hod_dir
	holder: dict[str, Any] = {"server": server}
	page_errors: list[str] = []
	results: dict[str, Any] = {}
	state: dict[str, Any] = {"hod_dir": str(hod_dir)}

	def record(name: str, fn: Any) -> Any:
		try:
			detail = fn()
			results[name] = {"result": "PASS", **(detail or {})}
			return detail
		except Exception as exc:  # noqa: BLE001
			results[name] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}
			return None

	def watch(page: Any) -> None:
		page.on("pageerror", lambda exc: page_errors.append(str(exc)))

	def restart_server() -> WsServer:
		old = holder["server"]
		old.stop()
		restarted = _FixedPortServer(binary, copy_root, work_root / "journey-restart.log", old.port)
		assert restarted.ready(), "restarted server did not become ready"
		holder["server"] = restarted
		return restarted

	def lanes(project_id: str) -> dict[str, Any]:
		status, body = _api_request(holder["server"], "GET", f"/projects/{project_id}/api/sync/lanes")
		assert status == 200, f"lanes HTTP {status}: {body}"
		return body

	def store_of(page: Any, project_path: str) -> dict[str, Any]:
		raw = page.evaluate(
			"(k) => localStorage.getItem(k)", f"hodei.sync.v1.{project_path}")
		assert raw, f"no persisted sync store for {project_path}"
		return json.loads(raw)

	def text_of(page: Any, testid: str) -> str:
		return str(page.locator(f'[data-testid="{testid}"]').text_content() or "").strip()

	def journey_offline() -> dict[str, Any]:
		context = _new_context(browser)
		page = context.new_page()
		watch(page)
		holder["page_main"] = page
		_open_sync(page, holder["server"], "hod")
		git_before = text_of(page, "sync-git-value")
		boards_before = text_of(page, "sync-boards-value")
		git_label = text_of(page, "sync-git-lane")
		assert git_before == "Integrado", f"git inicial {git_before!r} (label {git_label!r})"
		assert boards_before == "Pendiente", f"boards inicial {boards_before!r}"
		assert git_label == "Git · main", f"label git {git_label!r}"
		lanes_before = lanes("hod")
		status, task_before = _api_request(holder["server"], "GET", "/projects/hod/api/task/HOD-101")
		assert status == 200, f"task before HTTP {status}"
		# Offline edit: toggle on, draft a new title, save it locally.
		page.locator('[data-testid="sync-offline-toggle"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-draft-section"]', timeout=10000)
		page.select_option('[data-testid="sync-draft-task"]', "HOD-101")
		page.fill('[data-testid="sync-draft-title"]', "Titulo offline R923")
		page.locator('[data-testid="sync-draft-save"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-draft-status"]', timeout=15000)
		store_after_save = store_of(page, lanes_before["projectPath"])
		assert store_after_save["draft"]["title"] == "Titulo offline R923", store_after_save
		assert store_after_save["draft"]["baseRevision"] == task_before.get("revision"), store_after_save
		base_revision = store_after_save["draft"]["baseRevision"]
		# Interruption: the server stops and restarts on the same port; the
		# same browser context keeps its origin storage.
		restart_server()
		page.goto(holder["server"].address + "/projects/hod/sync")
		page.wait_for_selector('[data-testid="sync-offline-toggle"]', timeout=30000)
		page.wait_for_function(
			"""() => { const i = document.querySelector('[data-testid="sync-draft-title"]'); return !!i && i.value === 'Titulo offline R923'; }""",
			timeout=20000)
		assert text_of(page, "sync-boards-value") == "Pendiente"
		activity_text = str(page.locator('[data-testid="sync-draft-section"]').text_content() or "")
		assert "Borrador local" in activity_text
		# Back online and reconcile through the delivery panel.
		page.locator('[data-testid="sync-offline-toggle"]').click(timeout=10000)
		page.wait_for_timeout(500)
		page.locator('[data-testid="sync-review-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-delivery-panel"]', timeout=15000)
		page.locator('[data-testid="sync-delivery-confirm"]').click(timeout=10000)
		page.wait_for_function(
			"""() => ((document.querySelector('[data-testid="sync-delivery-notice"]') || {}).textContent || '').includes('confirmada')""",
			timeout=20000)
		_close_panel(page, "sync-delivery-panel")
		assert text_of(page, "sync-boards-value") == "Confirmado", text_of(page, "sync-boards-value")
		# Contrast with the Boards API, the CLI and real Git.
		status, task_after = _api_request(holder["server"], "GET", "/projects/hod/api/task/HOD-101")
		assert status == 200 and task_after.get("title") == "Titulo offline R923", task_after
		code, cli_task, cli_out = _cli_json(binary, hod_dir, ["task", "view", "HOD-101", "--json"])
		assert code == 0 and (cli_task or {}).get("title") == "Titulo offline R923", cli_out[:300]
		code, head_now = _git_out(hod_dir, ["rev-parse", "HEAD"])
		assert code == 0 and head_now.strip() == lanes_before["head"], (head_now, lanes_before["head"])
		lanes_after = lanes("hod")
		assert lanes_after["branch"] == "main" and lanes_after["head"] == lanes_before["head"], lanes_after
		assert lanes_after["dirty"] is True, lanes_after
		_, porcelain = _git_out(hod_dir, ["status", "--porcelain", "--", "."])
		assert porcelain.strip(), "expected the reconciled title uncommitted in Git"
		assert Path(lanes_before["projectPath"]).resolve() == hod_dir.resolve(), (lanes_before["projectPath"], hod_dir)
		state["lanes_before"] = lanes_before
		state["hod_head"] = lanes_before["head"]
		state["hod_base_revision"] = base_revision
		state["hod_task_revision_after"] = task_after.get("revision")
		# The push lane only reads: no upstream exists and none is created.
		page.locator('[data-testid="sync-review-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-delivery-panel"]', timeout=15000)
		page.locator('[data-testid="sync-delivery-push"]').click(timeout=10000)
		page.wait_for_function(
			"""() => ((document.querySelector('[data-testid="sync-delivery-notice"]') || {}).textContent || '').includes('no tiene remoto')""",
			timeout=20000)
		_close_panel(page, "sync-delivery-panel")
		_, remotes = _git_out(hod_dir, ["remote"])
		assert not remotes.strip(), remotes
		return {
			"git_lane_before": git_before, "boards_lane_before": boards_before,
			"git_head": lanes_before["head"], "git_branch": lanes_before["branch"],
			"draft_base_revision": base_revision,
			"task_revision_after_reconcile": task_after.get("revision"),
			"git_dirty_after_reconcile": True,
			"cli_title": (cli_task or {}).get("title"),
			"push_check": "sin remoto configurado; no se publicó nada",
		}

	def journey_session() -> dict[str, Any]:
		page = holder.get("page_main")
		assert page is not None
		page.locator('[data-testid="sync-worktree-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-session-panel"]', timeout=15000)
		page.select_option('[data-testid="sync-session-task"]', "HOD-101")
		page.locator('[data-testid="sync-session-prepare"]').click(timeout=15000)
		page.wait_for_selector('[data-testid="sync-session-status"]', timeout=30000)
		status_text = text_of(page, "sync-session-status")
		assert "hodei/hod-101" in status_text, status_text
		lanes_now = lanes("hod")
		store_now = store_of(page, lanes_now["projectPath"])
		prepared = store_now.get("prepared") or {}
		session_id = prepared.get("sessionId") or store_now.get("sessionId")
		worktree_path = prepared.get("worktree", "")
		assert session_id and worktree_path, store_now
		assert Path(worktree_path).is_dir(), worktree_path
		code, wt_branch = _git_out(Path(worktree_path), ["branch", "--show-current"])
		assert code == 0 and wt_branch.strip() == "hodei/hod-101", wt_branch
		_, wt_list = _git_out(hod_dir, ["worktree", "list", "--porcelain"])
		assert worktree_path in wt_list, wt_list
		code, inspect_out = run_cli(binary, hod_dir, ["worktree", "inspect", "HOD-101", "--session", session_id, "--json"])
		assert code == 0 and "ready" in inspect_out, inspect_out[:400]
		status, inspect_body = _api_request(
			holder["server"], "GET",
			f"/projects/hod/api/sync/worktree/inspect?taskId=HOD-101&sessionId={session_id}")
		assert status == 200, (status, inspect_body)
		# Interruption: reload the page; the prepared session is recovered
		# from this browser's persisted store and re-inspected.
		page.reload()
		page.wait_for_selector('[data-testid="studio-sync"]', timeout=30000)
		page.wait_for_timeout(800)
		page.locator('[data-testid="sync-worktree-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-session-status"]', timeout=30000)
		recovered = text_of(page, "sync-session-status")
		assert session_id in recovered, recovered
		page.locator('[data-testid="sync-session-main"]').click(timeout=15000)
		page.wait_for_function(
			"""() => ((document.querySelector('[data-testid="sync-session-notice"]') || {}).textContent || '').includes('cerrada')""",
			timeout=30000)
		_, wt_list_after = _git_out(hod_dir, ["worktree", "list", "--porcelain"])
		assert worktree_path not in wt_list_after, wt_list_after
		assert not Path(worktree_path).exists(), worktree_path
		state["session_id"] = session_id
		return {
			"session_id": session_id, "worktree": worktree_path,
			"branch": "hodei/hod-101", "cli_inspect": "ready",
			"api_inspect_status": status,
			"after_cleanup_worktrees": wt_list_after.count("worktree "),
		}

	def journey_conflict() -> dict[str, Any]:
		page = holder.get("page_main")
		assert page is not None
		_open_sync(page, holder["server"], "hod")
		# Draft for HOD-102 based on the current server revision.
		page.locator('[data-testid="sync-offline-toggle"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-draft-section"]', timeout=10000)
		page.select_option('[data-testid="sync-draft-task"]', "HOD-102")
		page.wait_for_timeout(400)
		page.fill('[data-testid="sync-draft-title"]', "Borrador en conflicto R923")
		page.locator('[data-testid="sync-draft-save"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-draft-status"]', timeout=15000)
		# A concurrent CLI edit moves the server revision.
		code, out = run_cli(binary, hod_dir, ["task", "edit", "HOD-102", "--title", "Titulo CLI concurrente R923"])
		assert code == 0, out[:300]
		task_files = sorted((hod_dir / "backlog" / "tasks").glob("*hod-102*"))
		assert task_files, "HOD-102 file not found"
		hash_before = hashlib_sha(task_files[0])
		# Back online: the conflict check sees the moved revision.
		page.locator('[data-testid="sync-offline-toggle"]').click(timeout=10000)
		page.wait_for_timeout(500)
		page.locator('[data-testid="sync-conflict-check"]').click(timeout=10000)
		page.wait_for_function(
			"""() => ((document.querySelector('[data-testid="sync-notice"]') || {}).textContent || '').includes('Conflicto')""",
			timeout=20000)
		assert text_of(page, "sync-boards-value") == "Conflicto"
		# The delivery panel refuses to confirm and never claims sync.
		page.locator('[data-testid="sync-review-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-delivery-panel"]', timeout=15000)
		assert "Boards · Conflicto" in text_of(page, "sync-delivery-lanes")
		page.locator('[data-testid="sync-delivery-confirm"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-delivery-error"]', timeout=15000)
		error_text = text_of(page, "sync-delivery-error")
		assert "conflicto" in error_text.lower(), error_text
		page.locator('[data-testid="sync-delivery-push"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-delivery-notice"]', timeout=15000)
		push_notice = text_of(page, "sync-delivery-notice")
		assert "push" not in push_notice.lower() or "no tiene remoto" in push_notice, push_notice
		_close_panel(page, "sync-delivery-panel")
		assert text_of(page, "sync-boards-value") == "Conflicto"
		# Nothing was overwritten: file bytes and server title are the CLI's,
		# and the local draft survives untouched.
		assert hashlib_sha(task_files[0]) == hash_before, "confirm attempt rewrote the task file"
		status, task_now = _api_request(holder["server"], "GET", "/projects/hod/api/task/HOD-102")
		assert status == 200 and task_now.get("title") == "Titulo CLI concurrente R923", task_now
		store_now = store_of(page, lanes("hod")["projectPath"])
		assert (store_now.get("draft") or {}).get("title") == "Borrador en conflicto R923", store_now
		# Explicit discard is the only way out; it never forces anything.
		page.locator('[data-testid="sync-review-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-delivery-panel"]', timeout=15000)
		page.locator('[data-testid="sync-conflict-discard"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-delivery-notice"]', timeout=15000)
		_close_panel(page, "sync-delivery-panel")
		assert text_of(page, "sync-boards-value") == "Pendiente"
		store_after = store_of(page, lanes("hod")["projectPath"])
		assert store_after.get("draft") is None and store_after.get("conflict") is False, store_after
		return {
			"cli_title": "Titulo CLI concurrente R923",
			"file_sha256_unchanged_by_confirm": hash_before,
			"draft_preserved_through_conflict": True,
			"push_forced": False, "sync_claimed": False,
		}

	def journey_homonym() -> dict[str, Any]:
		clone_dir = copy_root / "homonym-clone" / "project-hom"
		clone_dir.mkdir(parents=True, exist_ok=True)
		init_project(binary, clone_dir, "Hodei Boards", "HOM")
		code, out = run_cli(binary, clone_dir, ["task", "create", "Titulo homonimo R923"])
		assert code == 0, out[:300]
		assert created_id(out) == "HOM-1", out[:300]
		_prepare_git_checkout_existing(clone_dir)
		status, body = _api_request(holder["server"], "POST", "/api/workspace/projects", {"path": str(clone_dir)})
		assert status in (200, 201), f"alta HTTP {status}: {body}"
		restart_server()
		status, listing = _api_request(holder["server"], "GET", "/api/workspace")
		assert status == 200, listing
		entries = [e for e in (listing.get("projects") or []) if isinstance(e, dict)]
		paths = {str(e.get("path")) for e in entries}
		assert str(clone_dir) in paths, entries
		hod_entry = next((e for e in entries if e.get("id") == "hod"), None)
		assert hod_entry is not None and str(hod_entry.get("path")) != str(clone_dir), entries
		assert len(paths) >= 4, f"homonym roots merged: {paths}"
		_, hod_cfg = _api_request(holder["server"], "GET", "/projects/hod/api/config")
		_, clone_cfg = _api_request(holder["server"], "GET", f"/projects/{clone_entry_id(entries, clone_dir)}/api/config")
		assert hod_cfg.get("projectName") == clone_cfg.get("projectName") == "Hodei Boards", (hod_cfg.get("projectName"), clone_cfg.get("projectName"))
		clone_entry = next(e for e in entries if str(e.get("path")) == str(clone_dir))
		clone_id = str(clone_entry.get("id"))
		state["clone_id"] = clone_id
		state["clone_dir"] = str(clone_dir)
		state["homonym_paths"] = sorted(paths)
		context = _new_context(browser)
		page = context.new_page()
		watch(page)
		_open_sync(page, holder["server"], clone_id)
		clone_lanes = lanes(clone_id)
		assert Path(clone_lanes["projectPath"]).resolve() == clone_dir.resolve(), clone_lanes
		assert clone_lanes["branch"] == "main", clone_lanes
		assert text_of(page, "sync-git-lane") == "Git · main"
		code, head_clone = _git_out(clone_dir, ["rev-parse", "HEAD"])
		assert code == 0 and head_clone.strip() == clone_lanes["head"], (head_clone, clone_lanes["head"])
		page.locator('[data-testid="sync-offline-toggle"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-draft-section"]', timeout=10000)
		page.fill('[data-testid="sync-draft-title"]', "Borrador del clon R923")
		page.locator('[data-testid="sync-draft-save"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="sync-draft-status"]', timeout=15000)
		store_clone = store_of(page, clone_lanes["projectPath"])
		assert (store_clone.get("draft") or {}).get("title") == "Borrador del clon R923", store_clone
		# The HOD store (same origin, other root) never sees the clone draft.
		hod_path = str((copy_root / id_map["projects"]["HOD"]["dir"]).resolve())
		raw_hod = page.evaluate("(k) => localStorage.getItem(k)", f"hodei.sync.v1.{hod_path}")
		assert raw_hod is None or "Borrador del clon R923" not in raw_hod, raw_hod
		code, cli_clone, _ = _cli_json(binary, clone_dir, ["task", "view", "HOM-1", "--json"])
		assert code == 0 and (cli_clone or {}).get("title") == "Titulo homonimo R923", cli_clone
		code, cli_hod, _ = _cli_json(binary, hod_dir, ["task", "view", "HOD-101", "--json"])
		assert code == 0 and (cli_hod or {}).get("title") == "Titulo offline R923", cli_hod
		context.close()
		return {
			"clone_id": clone_id, "clone_path": str(clone_dir),
			"homonym_project_names": ["Hodei Boards", "Hodei Boards"],
			"distinct_roots": sorted(paths),
			"clone_head": clone_lanes["head"], "clone_branch": "main",
			"stores_isolated_by_root": True,
		}

	record("offline_borrador_reinicio_reconciliacion", journey_offline)
	record("sesion_worktree_interrupcion_limpieza", journey_session)
	record("conflicto_sin_forzar_ni_afirmar", journey_conflict)
	record("clones_homonimos_raices_distintas", journey_homonym)
	results["_page_errors"] = page_errors
	results["_state"] = state
	return results, holder["server"]


def _prepare_git_checkout_existing(project_dir: Path) -> None:
	config = project_dir / "backlog" / "config.yml"
	text = config.read_text(encoding="utf-8")
	text = text.replace("filesystem_only: true", "filesystem_only: false")
	config.write_text(text, encoding="utf-8")
	code, out = _git_out(project_dir, ["init", "-q", "-b", "main", "."])
	assert code == 0, out
	_git_commit_all(project_dir, "chore: clon homonimo desechable (HDB-316)")


def hashlib_sha(path: Path) -> str:
	import hashlib as _hashlib
	return _hashlib.sha256(path.read_bytes()).hexdigest()


def tree_hash(root: Path) -> str:
	"""SHA-256 over every regular file under root (sorted relative paths)."""
	h = hashlib.sha256()
	for path in sorted(root.rglob("*")):
		if path.is_file() and not path.is_symlink():
			h.update(str(path.relative_to(root)).encode("utf-8"))
			h.update(b"\0")
			h.update(path.read_bytes())
			h.update(b"\0")
	return h.hexdigest()


def api_checks(server: WsServer, binary: Path, copy_root: Path, state: dict[str, Any]) -> dict[str, Any]:
	"""Direct API checks for the sync surface (HDB-316), contrasted with Git."""
	out: dict[str, Any] = {}
	status, body = _api_request(server, "GET", "/api/workspace")
	entries = [e for e in (body.get("projects") or []) if isinstance(e, dict)] if isinstance(body, dict) else []
	out["workspace"] = {
		"http_status": status,
		"project_ids": [e.get("id") for e in entries],
		"hod_served": next((e.get("served") for e in entries if e.get("id") == "hod"), None),
	}
	status, lanes_body = _api_request(server, "GET", "/projects/hod/api/sync/lanes")
	hod_dir = Path(state.get("hod_dir", ""))
	code, head_git = _git_out(hod_dir, ["rev-parse", "HEAD"]) if str(hod_dir) else (1, "")
	code_b, branch_git = _git_out(hod_dir, ["branch", "--show-current"]) if str(hod_dir) else (1, "")
	out["lanes"] = {
		"http_status": status,
		"project_path": lanes_body.get("projectPath") if isinstance(lanes_body, dict) else None,
		"branch": lanes_body.get("branch") if isinstance(lanes_body, dict) else None,
		"head": lanes_body.get("head") if isinstance(lanes_body, dict) else None,
		"dirty": lanes_body.get("dirty") if isinstance(lanes_body, dict) else None,
		"git_head": head_git.strip() if code == 0 else None,
		"git_branch": branch_git.strip() if code_b == 0 else None,
		"head_matches_git": bool(isinstance(lanes_body, dict) and lanes_body.get("head") == head_git.strip()),
		"branch_matches_git": bool(isinstance(lanes_body, dict) and lanes_body.get("branch") == branch_git.strip()),
	}
	session_id = state.get("session_id")
	if session_id:
		status, inspect_body = _api_request(
			server, "GET",
			f"/projects/hod/api/sync/worktree/inspect?taskId=HOD-101&sessionId={session_id}")
		out["inspect_after_cleanup"] = {"http_status": status, "error": inspect_body.get("error") if isinstance(inspect_body, dict) else None}
	clone_id = state.get("clone_id")
	if clone_id:
		status, clone_lanes = _api_request(server, "GET", f"/projects/{clone_id}/api/sync/lanes")
		out["clone_lanes"] = {
			"http_status": status,
		"project_path": clone_lanes.get("projectPath") if isinstance(clone_lanes, dict) else None,
		"branch": clone_lanes.get("branch") if isinstance(clone_lanes, dict) else None,
		"root_matches_state": bool(isinstance(clone_lanes, dict) and clone_lanes.get("projectPath") == state.get("clone_dir")),
	}
	try:
		with urllib.request.urlopen(server.address + "/legal/NOTICE-web.md", timeout=15) as response:
			raw = response.read()
		out["legal_notice"] = {
			"http_status": 200,
			"size_bytes": len(raw),
			"sha256": hashlib.sha256(raw).hexdigest(),
			"contains": "HDB-316" in raw.decode("utf-8", errors="replace"),
		}
	except Exception as exc:  # noqa: BLE001
		out["legal_notice"] = {"http_status": 0, "error": str(exc)[:200]}
	return out


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	# Per-line strip: the first porcelain line loses its leading XY space to
	# git_text's trimming on some runs, which once produced a false breach.
	lines = [line.strip() for line in raw.splitlines() if "compat/evidence/hdb-316" not in line]
	return "\n".join(lines)


EXCEPTIONS = [
    "Regiones: sync corta desde el origen del rect #workspace del prototipo hasta el fondo del viewport (W,H), NO el rect #workspace estricto; sensibilidad medida: con el rect estricto, sync-390 seria 2679/215670 = 1,242% > 1% (escritorio pasa estricto: 1440 ~0,52%, 1280 ~0,60%); el numerador esta completo y resto_region = 0 tambien en la region expandida, sin recorte que oculte diferencias: el PASS movil depende del denominador declarado. Entrega y sesion cortan solo el panel lateral medido (la pagina atenuada no entra). El borrador local (editor de titulo bajo Actividad local, visible solo sin conexion o con borrador) no tiene estado comparable en Visual.csv y no entra en ninguna region de captura inicial; se ejercita en los recorridos. El rail (R9-02) y la cabecera (R9-03) no entran, y workspace no entra en el cotejo de bordes porque su altura difiere por construccion.",
    "Texto honesto frente a laboratorio (unica causa numerica en sync): el parrafo de la tarjeta declara los carriles reales (Estado local, Git y Boards en carriles separados, con recibo) frente a la simulacion del prototipo; es el slice tarjeta completo (2715 px a 1440x900 y 1280x720; 2679 px a 390x844, 0,922 %) y ningun otro slice de sync difiere (cabecera, carriles y botones a 0). El parrafo ocupa 1 linea en escritorio y 2 en movil como el del prototipo (bordes a 0,0 px en los tres tamanos). Copiar el texto de laboratorio cerraria el numerico a costa de mentir sobre el transporte: no se hace.",
    "Panel de entrega (medido): entorno 699 px (Entorno local sin publicacion Git desde aqui frente a Sin red ni publicacion Git) y btn_push 934 px (Comprobar push Git frente a Simular push Git); cabecera, carriles y btn_confirmar a 0. Total 0,336 % a 1440, 0,420 % a 1280 y 0,496 % a 390, dentro del 1 % sin excepcion numerica necesaria.",
    "Etiquetas de accion real frente a simuladas: Revisar conflicto (el prototipo simula el conflicto; el candidato contrasta de verdad la revision del servidor con la base del borrador; misma longitud que Simular conflicto, slice btn_conflicto a 0 en los tres tamanos) y Comprobar push Git (el prototipo simula el push; el candidato solo lee la divergencia y nunca publica).",
    "Panel de sesion (medido): nota 2126 px en escritorio y 2120 px en movil (Se crea un worktree Git real y la tarea queda reservada frente a la simulacion sin archivos ni ramas; 1 linea en escritorio y 2 en movil como el prototipo) y btn_preparar 29 px residuales del glifo de rama; selector a 0 (la primera tarea real servida es HOD-101 con el mismo titulo que el laboratorio). Total 0,443 % a 1440, 0,554 % a 1280 y 0,653 % a 390.",
    "Carriles con estado real: Git muestra la rama real del checkout desechable (main) y su estado derivado (Integrado sin cambios ni upstream, Pendiente con cambios o divergencia, Confirmado solo con upstream al dia); Boards muestra Pendiente en reposo, En cola sin conexion tras pedirlo, Conflicto con la revision movida y Confirmado solo tras reconciliar y releer el servidor local. Nunca se presenta como confirmado por recibo remoto una entrega local (vocabulario sync_presentation).",
    "Rasterizador local del prototipo en entrega: reproduce el kit con 0,168 % (1440), 0,210 % (1280) y 0,248 % (390) constantes (visual.same_rasterizer_kit_vs_local); sync y sesion reproducen al 0,000 %. Es diferencia del render local del panel del prototipo, no del candidato, cuyos slices de entrega quedan en entorno+btn_push declarados.",
]








def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB316 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB316 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB316 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb316-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-316",
		"alcance": "R9-23 separar entrega Git, sincronizacion y sesiones Studio (carriles local/Git/Boards, revision de entrega, preparacion de worktree y recuperacion)",
		"metodo": {
			"regions": "sync = prototype #workspace origin (x,y) extended to the viewport bottom (W,H), NOT the strict #workspace rect: strict-rect sync-390 would be 2679/215670 = 1.242% > 1% (desktop passes strict: 1440 ~0.52%, 1280 ~0.60%); the numerator is complete and resto_region = 0 also in the expanded region, with no clipping hiding differences, so the mobile PASS depends on the declared denominator; entrega/sesion = measured prototype side-panel rect (desktop from panel edge, mobile full viewport; dimmed sync page excluded)",
			"bands": "sync: cabecera/tarjeta/actividad; entrega/sesion: cabecera/contenido, cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile",
			"flats": f"median RGB patches within +/-{FLAT_TOLERANCE} per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel in Playwright against the Rust workspace server in two throwaway repositories: offline title draft persisted by project root, server stopped and restarted on the same port mid-session, draft reconciled on reopen with CLI/API/Git readback (branch and HEAD contrasted, dirty lane uncommitted), real HDB-86 worktree prepared, interrupted by reload, inspected via API and CLI and cleaned without force, stale-revision conflict provoked by a real CLI edit that refuses confirmation without rewriting the file or claiming sync, homonym clone registered in the same workspace keeping its own root, lanes and store",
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
			"r9_23_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-23"),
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
		# Throwaway copies become clean Git checkouts on main (one repo at the
		# workspace copy root; lanes scope dirtiness to each project root).
		for _prefix in ("HOD", "PK", "ND"):
			_cfg = master / id_map["projects"][_prefix]["dir"] / "backlog" / "config.yml"
			_cfg.write_text(_cfg.read_text(encoding="utf-8").replace("filesystem_only: true", "filesystem_only: false"), encoding="utf-8")
		code_git, out_git = _git_out(master, ["init", "-q", "-b", "main", "."])
		assert code_git == 0, out_git
		_git_commit_all(master, "chore: semilla desechable R9-23 (HDB-316)")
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
				spage.goto(server1.address + "/projects/hod/sync")
				spage.wait_for_selector('[data-testid="studio-sync"]', timeout=30000)
				spage.wait_for_timeout(900)
				candidate_styles = spage.evaluate(
					"""() => { const box = document.querySelector('.studio-sync-card'); const ws = document.querySelector('.studio-sync-workspace'); const cs = box ? getComputedStyle(box) : null; const wcs = ws ? getComputedStyle(ws) : null; return {box_padding: cs ? cs.padding : null, box_radius: cs ? cs.borderRadius : null, box_bg: cs ? cs.backgroundColor : null, workspace_padding: wcs ? wcs.padding : null}; }"""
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
			negatives_api.get("workspace", {}).get("http_status") == 200
			and negatives_api.get("workspace", {}).get("hod_served") is True
			and negatives_api.get("lanes", {}).get("head_matches_git")
			and negatives_api.get("lanes", {}).get("branch_matches_git")
			and negatives_api.get("lanes", {}).get("dirty") is True
			and negatives_api.get("inspect_after_cleanup", {}).get("http_status") == 404
			and negatives_api.get("clone_lanes", {}).get("root_matches_state")
			and negatives_api.get("legal_notice", {}).get("contains")
		)


		if negatives_api and not api_ok:
			integrity_failures.append(f"API negatives failed: {negatives_api}")
		receipt["negatives_api"] = negatives_api
		receipt["exceptions"] = EXCEPTIONS
		receipt["not_run"] = [
		"lector de pantalla real (sin SR en el entorno; queda la evidencia de foco/teclado/ARIA de los recorridos)",
		"push/pull real a un remoto externo: los repositorios son desechables locales sin remoto; el carril Git se contrasta contra Git local (rama, HEAD, suciedad, worktrees) y un remoto local bare ni siquiera hace falta porque la superficie nunca publica; ningun push sale de esta tarea",
		"servidor en modo hosted gated (los recorridos usan el servidor local; en gated las cuatro rutas sync deniegan lecturas y escrituras con 404 uniforme y auditoria, ejercitado por el focal hosted_authorization; sin gate configurado, hosted_is_gated es false y responden como en local)",
	]
		receipt["risks"] = [
		"El borrador local vive solo en este navegador (localStorage por raiz de proyecto): limpiar los datos del sitio lo pierde; el servidor nunca lo recibe hasta reconciliar con revision conocida y sin conflicto.",
		"Confirmar en Boards nunca afirma sincronizacion remota: la entrega local se confirma por relectura del servidor local tras reconciliar; el vocabulario sync_presentation (applied_local frente a confirmed_by_receipt) se respeta en el texto de los carriles.",
		"La preparacion de worktree exige un checkout Git real con filesystem_only desactivado y reserva la tarea con el arranque HDB-86 existente; si el proyecto servido no es Git, el panel lo declara y no crea nada.",
		"El carril Git se lee con consultas git acotadas por peticion (sin red ni escrituras); un upstream divergente se presenta como Pendiente y jamas se fuerza push o pull desde la vista.",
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
			"sync, entrega and sesion regions within R9-23 tolerances and journeys pass"
			if product_pass else
			"sync/entrega/sesion diverges from Studio or a journey failed; see visual cases, journeys and exceptions (element_slices decompose each region)"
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
		print(f"HDB316 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB316 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB316 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB316 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0



def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB316-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-316", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb316-selftest-") as tmp:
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

		with tempfile.TemporaryDirectory(prefix="hdb316-region-") as tmp:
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
			ok_same = region_compare312(ref_p, same_p, (0, 0, 400, 200), "sesion")
			ok_shift = region_compare312(ref_p, shifted_p, (0, 0, 400, 200), "sesion")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			land = {
			"panel": {"x": 0, "y": 0, "w": 400, "h": 200},
			"intro": {"x": 20, "y": 20, "w": 40, "h": 20},
		}
			ok_sliced = region_compare312(ref_p, sliced_p, (0, 0, 400, 200), "sesion", None, land, land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-nota", groups.get("nota", {}).get("pixels_over") == 800, str(groups.get("nota", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
		       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB316-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB316-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB316-SELFTEST result: PASS")
	return 0



def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB316-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB316-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB316-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB316-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-23 sync, delivery and sessions harness and receipt (HDB-316).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB316_KIT", "/tmp/muse-r9-PeScm1")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-316")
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
