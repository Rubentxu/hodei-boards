#!/usr/bin/env python3
"""R9-25 preferences, diagnostic and legal-notices harness and receipt (HDB-315).

Extends the R9-06 harness (``hdb313_receipt.py``), which extends R9-03,
R9-07, R9-04, R9-02 and R9-01: the same kit reference verification, seed
builder and isolation discipline, plus the delivered Studio settings
regions (light settings, dark theme, compact density and the key
diagnostic panel) and real journeys with readback: theme, density,
actor and classic project-group preferences survive a server restart,
the preferences export is scanned and rehearsed in an isolated
browser profile, invalid copies are rejected without writes, the
homonym diagnostic writes nothing, and the HDB-277 About notices stay
reachable in both presentations.

Exit-code contract (no false successes), mirroring HDB-313:

- ``0`` — harness integrity holds (references verify, seed/CLI agrees,
  both capture runs agree, journeys executed, negatives detected). The
  product verdict lives in the receipt; ``--strict-product`` also exits
  ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):

- ``settings`` / ``oscuro`` / ``compacto``: the prototype ``#workspace``
  rect (main area below the Studio topbar), light by default, dark
  theme, and compact density; About and the classic form below the
  prototype groups are outside the region.
- ``diagnostico``: the side panel itself — desktop measured panel
  rect, mobile the full viewport. The exact box is cut from the
  prototype panel rect measured locally. The dimmed settings page
  under the backdrop is not compared here.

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

STATES = ["settings", "diagnostico", "oscuro", "compacto"]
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
	if state == "diagnostico":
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
	if state == "diagnostico":
		head_bottom = _rect_bottom(landmarks, "head", 68)
		finding_top = _band_int(landmarks, "finding", head_bottom + 80)
		return [("cabecera", 0, head_bottom), ("resumen", head_bottom, finding_top), ("contenido", finding_top, height)]
	ws = landmarks.get("workspace") or {}
	top = int(round(float(ws.get("y", 60))))
	box1_top = _band_int(landmarks, "box_project", top + 80)
	box2_top = _band_int(landmarks, "box_prefs", box1_top + 120)
	box3_top = _band_int(landmarks, "box_copy", box2_top + 100)
	return [("cabecera", top, box1_top), ("proyecto", box1_top, box2_top), ("preferencias", box2_top, box3_top), ("copia", box3_top, height)]


def flat_points(state: str, landmarks: dict[str, Any], width: int,
                height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	if state == "diagnostico":
		head = landmarks.get("head")
		if head:
			points["panel_paper"] = (float(head["x"]) + float(head["w"]) - 120.0, float(head["y"]) + 6.0)
		finding = landmarks.get("finding")
		if finding:
			points["finding_paper"] = (float(finding["x"]) + float(finding["w"]) - 5.0, float(finding["y"]) + float(finding["h"]) / 2.0)
	else:
		box = landmarks.get("box_project")
		if box:
			points["box_paper"] = (float(box["x"]) + float(box["w"]) - 8.0, float(box["y"]) + 8.0)
			points["workspace_bg"] = (float(box["x"]) + float(box["w"]) + 12.0, float(box["y"]) + float(box["h"]) + 6.0)
		button = landmarks.get("btn_theme")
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
	if state == "diagnostico":
			groups = [
			("cabecera", _one(proto, "head") + _one(proto, "title") + _one(proto, "close"),
			 _one(cand, "head") + _one(cand, "title") + _one(cand, "close")),
			("resumen", _one(proto, "summary"), _one(cand, "summary")),
			("hallazgos", _one(proto, "finding"), _one(cand, "finding")),
			("nota", _one(proto, "note"), _one(cand, "note")),
			("acciones", _one(proto, "export_btn"), _one(cand, "export_btn")),
			("resto_region", _one(proto, "panel"), _one(cand, "panel")),
		]
	else:
		def pair(key: str) -> tuple[list[Any], list[Any]]:
			return _one(proto, key), _one(cand, key)
		groups = [
			("cabecera", pair("title")[0], pair("title")[1]),
			("linea_proyecto", pair("project_line")[0], pair("project_line")[1]),
			("btn_proyecto", pair("btn_project")[0], pair("btn_project")[1]),
			("btn_nuevo", pair("btn_new")[0], pair("btn_new")[1]),
			("btn_tema", pair("btn_theme")[0], pair("btn_theme")[1]),
			("btn_densidad", pair("btn_density")[0], pair("btn_density")[1]),
			("btn_diagnostico", pair("btn_diagnose")[0], pair("btn_diagnose")[1]),
			("btn_guardar_copia", pair("btn_copy_save")[0], pair("btn_copy_save")[1]),
			("btn_recuperar", pair("btn_recover")[0], pair("btn_recover")[1]),
			("btn_exportar", pair("btn_export")[0], pair("btn_export")[1]),
			("btn_restablecer", pair("btn_reset")[0], pair("btn_reset")[1]),
			("caja_proyecto", pair("box_project")[0] + pair("head_project")[0], pair("box_project")[1] + pair("head_project")[1]),
			("caja_preferencias", pair("box_prefs")[0] + pair("head_prefs")[0], pair("box_prefs")[1] + pair("head_prefs")[1]),
			("caja_copia", pair("box_copy")[0] + pair("head_copy")[0] + pair("copy_line")[0], pair("box_copy")[1] + pair("head_copy")[1] + pair("copy_line")[1]),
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


PROTO_SETTINGS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byText = (t, root) => Array.from((root || document).querySelectorAll('button')).find(b => (b.textContent || '').trim().startsWith(t) && b.getBoundingClientRect().width > 0);
  const ws = document.querySelector('#workspace');
  const boxes = ws ? Array.from(ws.querySelectorAll('.box')) : [];
  const h2In = (box) => box ? rect(box.querySelector('h2')) : null;
  const pIn = (box) => box ? rect(box.querySelector('p')) : null;
  return {
    workspace: rect(ws),
    title: rect(Array.from(document.querySelectorAll('h1')).find(h => (h.textContent || '').trim() === 'Ajustes')),
    box_project: rect(boxes[0]),
    box_prefs: rect(boxes[1]),
    box_copy: rect(boxes[2]),
    head_project: h2In(boxes[0]),
    head_prefs: h2In(boxes[1]),
    head_copy: h2In(boxes[2]),
    project_line: pIn(boxes[0]),
    copy_line: pIn(boxes[2]),
    btn_project: rect(byText('Proyecto y definición de terminado', ws)),
    btn_new: rect(byText('Nuevo proyecto', ws)),
    btn_theme: rect(byText('Cambiar tema', ws)),
    btn_density: rect(byText('Alternar densidad', ws)),
    btn_diagnose: rect(byText('Diagnóstico', ws)),
    btn_copy_save: rect(byText('Guardar punto de restauración', ws)),
    btn_recover: rect(byText('Recuperar copia local', ws)),
    btn_export: rect(byText('Exportar espacio JSON', ws)),
    btn_reset: rect(byText('Restablecer ejemplos', ws)),
  };
}
"""

PROTO_DIAG_JS = r"""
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
    summary: rect(paras[0] || null),
    finding: rect(body ? body.querySelector('.box') : null),
    note: rect(paras.find(p => (p.textContent || '').startsWith('Lectura')) || null),
    export_btn: rect(btnByText('Exportar informe')),
  };
}
"""

CAND_SETTINGS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const boxes = document.querySelectorAll('.studio-settings-box');
  return {
    workspace: rect(document.querySelector('.studio-settings-workspace')),
    title: rect(document.querySelector('.studio-settings-title')),
    box_project: rect(boxes[0]),
    box_prefs: rect(boxes[1]),
    box_copy: rect(boxes[2]),
    head_project: rect(boxes[0] ? boxes[0].querySelector('h2') : null),
    head_prefs: rect(boxes[1] ? boxes[1].querySelector('h2') : null),
    head_copy: rect(boxes[2] ? boxes[2].querySelector('h2') : null),
    project_line: rect(byId('studio-settings-project-line')),
    copy_line: rect(boxes[2] ? boxes[2].querySelector('p') : null),
    btn_project: rect(byId('studio-settings-project-open')),
    btn_new: rect(byId('studio-settings-new-project')),
    btn_theme: rect(byId('studio-settings-theme-toggle')),
    btn_density: rect(byId('studio-settings-density-toggle')),
    btn_diagnose: rect(byId('studio-settings-diagnose-open')),
    btn_copy_save: rect(byId('studio-settings-copy-save')),
    btn_recover: rect(byId('studio-settings-recover-open')),
    btn_export: rect(byId('studio-settings-export')),
    btn_reset: rect(byId('studio-settings-reset-open')),
  };
}
"""

CAND_DIAG_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const panel = byId('studio-settings-diagnose-dialog');
  return {
    panel: rect(panel),
    head: rect(panel ? panel.querySelector(':scope > div:first-child') : null),
    title: rect(panel ? panel.querySelector('h2') : null),
    close: rect(panel ? Array.from(panel.querySelectorAll('button')).find(b => b.getAttribute('aria-label') === 'Cerrar') : null),
    summary: rect(byId('studio-settings-diagnose-summary')),
    finding: rect(byId('studio-settings-diagnose-empty') || byId('studio-settings-diagnose-finding')),
    note: rect(panel ? Array.from(panel.querySelectorAll('p')).find(p => (p.textContent || '').startsWith('Lectura de los proyectos')) : null),
    export_btn: rect(byId('studio-settings-diagnose-export')),
  };
}
"""


def edge_compare312(state: str, proto: dict[str, Any], cand: dict[str, Any],
                    width: int) -> dict[str, Any]:
	tol = edge_tolerance(width)
	if state == "diagnostico":
		keys = ("panel", "head", "title", "close", "summary", "finding", "note", "export_btn")
	else:
		keys = ("title", "project_line", "btn_project", "btn_new", "btn_theme",
		        "btn_density", "btn_diagnose", "btn_copy_save", "btn_recover", "btn_export",
		        "btn_reset", "box_project", "box_prefs", "box_copy")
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
	"""Render the kit prototype settings states: landmarks and raster check."""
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
		page.evaluate("go('settings',1)")
		page.wait_for_timeout(800)
		page.evaluate("document.fonts.ready")
		landmarks[f"settings-{width}"] = page.evaluate(PROTO_SETTINGS_JS)
		shot = outdir / f"settings-{width}.png"
		page.screenshot(path=str(shot), animations="disabled")
		screenshots[f"settings-{width}"] = shot
		page.evaluate("() => { document.body.classList.remove('compact'); document.body.classList.remove('dark'); theme(); }")
		page.wait_for_timeout(800)
		page.evaluate("document.fonts.ready")
		landmarks[f"oscuro-{width}"] = page.evaluate(PROTO_SETTINGS_JS)
		shot2 = outdir / f"oscuro-{width}.png"
		page.screenshot(path=str(shot2), animations="disabled")
		screenshots[f"oscuro-{width}"] = shot2
		page.evaluate("() => { document.body.classList.remove('dark'); document.body.classList.add('compact'); }")
		page.wait_for_timeout(600)
		page.evaluate("document.fonts.ready")
		landmarks[f"compacto-{width}"] = page.evaluate(PROTO_SETTINGS_JS)
		shot3 = outdir / f"compacto-{width}.png"
		page.screenshot(path=str(shot3), animations="disabled")
		screenshots[f"compacto-{width}"] = shot3
		page.evaluate("() => { document.body.classList.remove('compact'); }")
		page.evaluate("integrity()")
		page.wait_for_selector("#modalTitle", timeout=10000)
		page.wait_for_timeout(700)
		page.evaluate("document.fonts.ready")
		landmarks[f"diagnostico-{width}"] = page.evaluate(PROTO_DIAG_JS)
		shot4 = outdir / f"diagnostico-{width}.png"
		page.screenshot(path=str(shot4), animations="disabled")
		screenshots[f"diagnostico-{width}"] = shot4
		page.close()
	same_rasterizer: dict[str, Any] = {}
	for key, shot in screenshots.items():
		state, width_s = key.rsplit("-", 1)
		width = int(width_s)
		height = 900 if width == 1440 else 720 if width == 1280 else 844
		box = region_box(state, width, height, landmarks[key])
		subdir = "pantallas" if state == "settings" else "estados"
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
		if key in ("close", "export_btn", "summary", "finding", "note", "btn_project", "btn_new", "btn_theme", "btn_density", "btn_diagnose", "btn_copy_save", "btn_recover", "btn_export", "btn_reset", "project_line")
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
	if state == "diagnostico":
		page.locator('[data-testid="studio-settings-diagnose-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-settings-diagnose-summary"]', timeout=20000)
	else:
		page.wait_for_selector('[data-testid="studio-settings"]', timeout=30000)
		page.wait_for_function(
			"""() => ((document.querySelector('[data-testid="studio-settings-project-line"]') || {}).textContent || '').includes('project-hod')""",
			timeout=20000,
		)
	if state == "oscuro":
		page.locator('[data-testid="studio-settings-theme-toggle"]').hover(timeout=10000)
		page.wait_for_timeout(400)
	page.wait_for_timeout(900)


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
	"""Capture the twelve Visual.csv R9-25 cases (4 states x 3 sizes)."""
	cases: list[dict[str, Any]] = []
	outdir = runs_dir / run_label
	outdir.mkdir(parents=True, exist_ok=True)
	landmark_js = {"settings": CAND_SETTINGS_JS, "oscuro": CAND_SETTINGS_JS,
	               "compacto": CAND_SETTINGS_JS, "diagnostico": CAND_DIAG_JS}
	for width, height in VIEWPORTS:
		for state in STATES:
			theme_init = "dark" if state == "oscuro" else "light"
			density_init = "compact" if state == "compacto" else "comfortable"
			context = browser.new_context(viewport={"width": width, "height": height}, locale="en-US",
			                              timezone_id="Europe/Madrid", color_scheme="light")
			context.add_init_script(
				"try { localStorage.setItem('hodei.studioNavigation', 'on');"
				" localStorage.setItem('hodei-local-actor', 'Ilargia');"
				f" localStorage.setItem('backlog-theme', '{theme_init}');"
				f" localStorage.setItem('hodei.taskDensity', '{density_init}'); }} catch (e) {{}}"
			)
			page = context.new_page()
			try:
				page.clock.set_fixed_time(FIXED_TIME_UTC)
			except Exception:
				pass
			page.goto(server.address + "/projects/hod/settings")
			_drive_candidate_state(page, state)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			cand_landmarks = page.evaluate(landmark_js[state])
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(state, proto_landmarks, width, height)
			subdir = "pantallas" if state == "settings" else "estados"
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


def _open_settings(page: Any, server: WsServer) -> None:
	page.goto(server.address + "/projects/hod/settings")
	page.wait_for_selector('[data-testid="studio-settings"]', timeout=30000)
	page.wait_for_function(
		"""() => ((document.querySelector('[data-testid="studio-settings-project-line"]') || {}).textContent || '').includes('project-hod')""",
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


def run_journeys(browser: Any, server: WsServer, binary: Path,
                 copy_root: Path, work_root: Path,
                 id_map: dict[str, Any]) -> tuple[dict[str, Any], WsServer]:
	"""Real journeys against the Rust server, CLI readback after writes."""
	dirs = {prefix: copy_root / id_map["projects"][prefix]["dir"] for prefix in ("HOD", "PK", "ND")}
	holder: dict[str, Any] = {"server": server}
	page_errors: list[str] = []
	results: dict[str, Any] = {}
	state: dict[str, Any] = {}
	homonym_title = "Clave homonima R925"

	def record(name: str, fn: Any) -> Any:
		try:
			detail = fn()
			results[name] = {"result": "PASS", **(detail or {})}
			return detail
		except Exception as exc:  # noqa: BLE001
			results[name] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}
			return None

	def new_page(context: Any) -> Any:
		page = context.new_page()
		page.on("pageerror", lambda exc: page_errors.append(str(exc)[:200]))
		try:
			page.clock.set_fixed_time(FIXED_TIME_UTC)
		except Exception:
			pass
		return page

	def journey_prefs_restart() -> dict[str, Any]:
		renamed = "Hodei Boards R925"
		context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
		                              timezone_id="Europe/Madrid", color_scheme="light")
		page = new_page(context)
		_open_settings(page, holder["server"])
		heading = str(page.locator('[data-testid="studio-settings"] section[aria-label="Proyecto"] h2').text_content() or "")
		# Project group second action reaches the classic form below the groups.
		page.locator('[data-testid="studio-settings-project-open"]').click(timeout=10000)
		page.wait_for_selector("#projectName", timeout=15000)
		page.wait_for_function(
			"""() => { const el = document.getElementById('studio-legacy-settings'); if (!el) return false; const r = el.getBoundingClientRect(); return r.top < window.innerHeight && r.bottom > 0; }""",
			timeout=15000,
		)
		legacy_visible_after_project_button = True
		page.evaluate("window.scrollTo(0, 0)")
		page.wait_for_timeout(500)
		# Theme and density through the settings group itself.
		page.locator('[data-testid="studio-settings-density-toggle"]').click(timeout=10000)
		page.wait_for_function(
			"""() => (document.querySelector('[data-testid="studio-settings-density-toggle"]') || {}).getAttribute('data-state') === 'compact'""",
			timeout=10000,
		)
		page.locator('[data-testid="studio-settings-theme-toggle"]').click(timeout=10000)
		page.wait_for_function(
			"""() => document.documentElement.classList.contains('dark')""",
			timeout=10000,
		)
		# Actor through the rail selector (the shared local actor store).
		page.wait_for_selector('[data-testid="studio-actor-select"]', timeout=20000)
		actor_options = [str(x or "").strip() for x in page.locator('[data-testid="studio-actor-select"] option').all_inner_texts()]
		actor_choice = next((x for x in actor_options if x and x != "Ilargia"), None)
		if not actor_choice:
			raise AssertionError(f"no alternative actor option in rail: {actor_options}")
		page.select_option('[data-testid="studio-actor-select"]', label=actor_choice, timeout=15000)
		page.wait_for_function(
			"""() => (localStorage.getItem('hodei-local-actor') || '').length > 0""",
			timeout=10000,
		)
		prefs_before_save = _prefs_snapshot(page)
		actor_value = page.evaluate("() => document.querySelector('[data-testid=\"studio-actor-select\"]').value")
		# Classic group save (project name) through the legacy form toolbar.
		page.locator('[data-testid="studio-settings-project-open"]').click(timeout=10000)
		page.wait_for_selector("#projectName", timeout=15000)
		page.fill("#projectName", renamed)
		page.wait_for_function(
			"""() => { const b = document.querySelector('[data-testid="settings-save"]'); return b && !b.disabled; }""",
			timeout=10000,
		)
		page.locator('[data-testid="settings-save"]').click(timeout=10000)
		page.get_by_text("Settings saved successfully!").wait_for(timeout=15000)
		status, config_after_save = _api_request(holder["server"], "GET", "/projects/hod/api/config")
		prefs_before_restart = _prefs_snapshot(page)
		# Restart the server on the same copy and the same browser
		# profile: preferences live in the profile, data on the server.
		old_port = holder["server"].port
		holder["server"].stop()
		restarted = _FixedPortServer(binary, copy_root, work_root / "run1-server-restart.log", old_port)
		holder["server"] = restarted
		if not restarted.ready():
			raise AssertionError("restarted server did not become ready")
		page2 = new_page(context)
		_open_settings(page2, restarted)
		prefs_after_restart = _prefs_snapshot(page2)
		heading_after = str(page2.locator('[data-testid="studio-settings"] section[aria-label="Proyecto"] h2').text_content() or "")
		status2, config_after_restart = _api_request(restarted, "GET", "/projects/hod/api/config")
		context.close()
		ok = bool(
			"HOD" in heading
			and legacy_visible_after_project_button
			and prefs_before_save["density"] == "compact"
			and prefs_before_save["theme"] == "dark"
			and prefs_before_restart["actor"] == actor_value
			and prefs_after_restart["density"] == "compact"
			and prefs_after_restart["theme"] == "dark"
			and prefs_after_restart["actor"] == actor_value
			and prefs_after_restart["htmlDark"] is True
			and renamed in heading_after
			and status == 200 and (config_after_save.get("projectName") == renamed)
			and status2 == 200 and (config_after_restart.get("projectName") == renamed)
		)
		if not ok:
			raise AssertionError(
				f"prefs/restart cotejo failed heading={heading!r} before={prefs_before_save} "
				f"restart={prefs_after_restart} actor_value={actor_value!r} heading_after={heading_after!r} "
				f"config={config_after_save.get('projectName')!r}/{config_after_restart.get('projectName')!r}"
			)
		return {
			"heading_before": heading.strip(),
			"legacy_visible_after_project_button": legacy_visible_after_project_button,
			"prefs_before_restart": prefs_before_restart,
			"prefs_after_restart": prefs_after_restart,
			"actor_choice_label": actor_choice,
			"actor_value": actor_value,
			"heading_after_restart": heading_after.strip(),
			"config_project_name_after_save": config_after_save.get("projectName"),
			"config_project_name_after_restart": config_after_restart.get("projectName"),
		}

	def journey_export_recovery() -> dict[str, Any]:
		context_a = _new_context(browser)
		page_a = new_page(context_a)
		_open_settings(page_a, holder["server"])
		page_a.locator('[data-testid="studio-settings-density-toggle"]').click(timeout=10000)
		page_a.locator('[data-testid="studio-settings-theme-toggle"]').click(timeout=10000)
		page_a.wait_for_function(
			"""() => document.documentElement.classList.contains('dark') && localStorage.getItem('hodei.taskDensity') === 'compact'""",
			timeout=10000,
		)
		export_path = work_root / "hodei-preferencias-export.json"
		with page_a.expect_download(timeout=15000) as download_info:
			page_a.locator('[data-testid="studio-settings-export"]').click(timeout=10000)
		download_info.value.save_as(str(export_path))
		export_text = export_path.read_text(encoding="utf-8")
		exported = json.loads(export_text)
		secret_hits = re.findall(r"(?i)secret|token|password|passwd|api[_-]?key|bearer|authorization", export_text)
		path_hits = re.findall(r"/var/|/home/|/tmp/|/Users/|[A-Za-z]:\\", export_text)
		other_project_hits = [needle for needle in ("HOD-", "PK-", "ND-") if needle in export_text]
		top_keys = sorted(exported.keys()) if isinstance(exported, dict) else []
		pref_keys = sorted((exported.get("preferences") or {}).keys()) if isinstance(exported, dict) else []
		prefs_a = _prefs_snapshot(page_a)
		store_before = tree_hash(copy_root)
		# Isolated recovery: a fresh browser profile (separate context)
		# applies the exported file; the live store must not change.
		context_b = _new_context(browser, actor=None)
		page_b = new_page(context_b)
		_open_settings(page_b, holder["server"])
		prefs_b_before = _prefs_snapshot(page_b)
		page_b.locator('[data-testid="studio-settings-recover-open"]').click(timeout=10000)
		page_b.wait_for_selector('[data-testid="studio-settings-recover-file"]', timeout=15000)
		page_b.set_input_files('[data-testid="studio-settings-recover-file"]', str(export_path))
		page_b.wait_for_function(
			"""() => ((document.querySelector('[data-testid="studio-settings-recover-text"]') || {}).value || '').includes('hodei-boards/preferences')""",
			timeout=15000,
		)
		page_b.locator('[data-testid="studio-settings-recover-apply"]').click(timeout=10000)
		page_b.wait_for_selector('[data-testid="studio-settings-recover-confirm-confirm"]', timeout=15000)
		confirm_text = str(page_b.locator('[data-testid="studio-settings-recover-confirm-dialog"]').text_content() or "")
		page_b.locator('[data-testid="studio-settings-recover-confirm-confirm"]').click(timeout=10000)
		page_b.wait_for_selector('[data-testid="studio-settings-recover-applied"]', timeout=15000)
		prefs_b_after = _prefs_snapshot(page_b)
		_close_panel(page_b, "studio-settings-recover-panel")
		# Reset in the isolated profile returns to the defaults.
		page_b.locator('[data-testid="studio-settings-reset-open"]').click(timeout=10000)
		page_b.wait_for_selector('[data-testid="studio-settings-reset-confirm"]', timeout=15000)
		page_b.locator('[data-testid="studio-settings-reset-confirm"]').click(timeout=10000)
		page_b.wait_for_function(
			"""() => (document.querySelector('[data-testid="studio-settings-theme-toggle"]') || {}).getAttribute('data-state') === 'light'""",
			timeout=10000,
		)
		prefs_b_reset = _prefs_snapshot(page_b)
		context_b.close()
		prefs_a_after = _prefs_snapshot(page_a)
		context_a.close()
		store_after = tree_hash(copy_root)
		ok = bool(
			isinstance(exported, dict)
			and exported.get("schema") == "hodei-boards/preferences"
			and exported.get("version") == 1
			and top_keys == ["preferences", "schema", "version"]
			and pref_keys == ["actor", "density", "theme"]
			and exported["preferences"] == {"theme": "dark", "density": "compact", "actor": "Ilargia"}
			and not secret_hits and not path_hits and not other_project_hits
			and prefs_b_before["theme"] != "dark"
			and prefs_b_after["theme"] == "dark" and prefs_b_after["density"] == "compact"
			and prefs_b_after["actor"] == "Ilargia" and prefs_b_after["htmlDark"] is True
			and "no se modificarán" in confirm_text
			and prefs_b_reset["theme"] == "light" and prefs_b_reset["density"] == "comfortable"
			and prefs_b_reset["actor"] is None
			and prefs_a_after == prefs_a
			and store_before == store_after
		)
		if not ok:
			raise AssertionError(
				f"export/recovery cotejo failed exported={exported} secret={secret_hits} paths={path_hits} "
				f"others={other_project_hits} b_before={prefs_b_before} b_after={prefs_b_after} "
				f"b_reset={prefs_b_reset} a={prefs_a}/{prefs_a_after} store_same={store_before == store_after}"
			)
		return {
			"exported": exported,
			"export_scan": {
				"secret_pattern_hits": secret_hits,
				"absolute_path_hits": path_hits,
				"other_project_key_hits": other_project_hits,
				"top_keys": top_keys,
				"preference_keys": pref_keys,
			},
			"prefs_profile_a": prefs_a,
			"prefs_profile_b_before": prefs_b_before,
			"prefs_profile_b_after_recovery": prefs_b_after,
			"prefs_profile_b_after_reset": prefs_b_reset,
			"confirm_text": confirm_text.strip()[:300],
			"live_store_hash_before": store_before,
			"live_store_hash_after": store_after,
			"live_store_unchanged": bool(store_before == store_after),
		}

	def journey_saved_copy() -> dict[str, Any]:
		context = _new_context(browser)
		page = new_page(context)
		_open_settings(page, holder["server"])
		page.locator('[data-testid="studio-settings-density-toggle"]').click(timeout=10000)
		page.wait_for_function(
			"""() => localStorage.getItem('hodei.taskDensity') === 'compact'""",
			timeout=10000,
		)
		page.locator('[data-testid="studio-settings-copy-save"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-settings-status"]', timeout=10000)
		status_text = str(page.locator('[data-testid="studio-settings-status"]').text_content() or "")
		saved_raw = page.evaluate("() => localStorage.getItem('hodei.prefs.copy.v1')")
		saved = json.loads(str(saved_raw or "{}"))
		page.locator('[data-testid="studio-settings-density-toggle"]').click(timeout=10000)
		page.wait_for_function(
			"""() => localStorage.getItem('hodei.taskDensity') === 'comfortable'""",
			timeout=10000,
		)
		page.locator('[data-testid="studio-settings-recover-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-settings-recover-saved"]', timeout=15000)
		page.locator('[data-testid="studio-settings-recover-saved"]').click(timeout=10000)
		page.locator('[data-testid="studio-settings-recover-apply"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-settings-recover-confirm-confirm"]', timeout=15000)
		page.locator('[data-testid="studio-settings-recover-confirm-confirm"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-settings-recover-applied"]', timeout=15000)
		prefs_after = _prefs_snapshot(page)
		context.close()
		ok = bool(
			"guardada" in status_text
			and saved.get("preferences", {}).get("density") == "compact"
			and prefs_after["density"] == "compact"
		)
		if not ok:
			raise AssertionError(f"saved copy cotejo failed status={status_text!r} saved={saved} after={prefs_after}")
		return {"status_text": status_text.strip(), "saved_copy": saved, "prefs_after_recovery": prefs_after}

	def journey_invalid_copies() -> dict[str, Any]:
		valid_prefs = {"theme": "light", "density": "comfortable", "actor": "Ilargia"}
		base = {"schema": "hodei-boards/preferences", "version": 1, "preferences": dict(valid_prefs)}
		cases = [
			("corrupt_json", "{not json"),
			("wrong_schema", json.dumps({**base, "schema": "other/schema"})),
			("future_version", json.dumps({**base, "version": 999})),
			("smuggled_fields", json.dumps({**base, "secret": "x", "preferences": {**valid_prefs, "projectData": "HOD-101 titulo ajeno"}})),
			("out_of_range_theme", json.dumps({**base, "preferences": {**valid_prefs, "theme": "neon"}})),
		]
		context = _new_context(browser, theme="dark", density="compact")
		page = new_page(context)
		store_before = tree_hash(copy_root)
		details: dict[str, Any] = {}
		for name, text in cases:
			_open_settings(page, holder["server"])
			prefs_before = _prefs_snapshot(page)
			page.locator('[data-testid="studio-settings-recover-open"]').click(timeout=10000)
			page.wait_for_selector('[data-testid="studio-settings-recover-text"]', timeout=15000)
			page.fill('[data-testid="studio-settings-recover-text"]', text)
			page.locator('[data-testid="studio-settings-recover-apply"]').click(timeout=10000)
			page.wait_for_selector('[data-testid="studio-settings-recover-error"]', timeout=15000)
			error_text = str(page.locator('[data-testid="studio-settings-recover-error"]').text_content() or "")
			confirm_count = page.locator('[data-testid="studio-settings-recover-confirm-dialog"]').count()
			prefs_after = _prefs_snapshot(page)
			details[name] = {
				"input": text[:160],
				"error": error_text.strip(),
				"confirm_dialog_opened": bool(confirm_count),
				"prefs_unchanged": bool(prefs_before == prefs_after),
				"prefs_before": prefs_before,
				"prefs_after": prefs_after,
			}
			_close_panel(page, "studio-settings-recover-panel")
		store_after = tree_hash(copy_root)
		context.close()
		ok = bool(
			all(d["error"] and not d["confirm_dialog_opened"] and d["prefs_unchanged"] for d in details.values())
			and store_before == store_after
		)
		if not ok:
			raise AssertionError(f"invalid copies cotejo failed details={details} store_same={store_before == store_after}")
		return {
			"cases": details,
			"live_store_hash_before": store_before,
			"live_store_hash_after": store_after,
			"live_store_unchanged": bool(store_before == store_after),
		}

	def journey_diagnostic() -> dict[str, Any]:
		created: dict[str, str] = {}
		for prefix in ("HOD", "PK"):
			code, out = run_cli(binary, dirs[prefix], ["task", "create", homonym_title])
			tid = created_id(out) if code == 0 else None
			if not tid:
				raise AssertionError(f"homonym create failed {prefix}: {out.strip()[:200]}")
			created[prefix] = tid
		state["diagnostic_homonyms"] = dict(created)
		store_before = tree_hash(copy_root)
		context = _new_context(browser)
		page = new_page(context)
		_open_settings(page, holder["server"])
		page.locator('[data-testid="studio-settings-diagnose-open"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-settings-diagnose-summary"]', timeout=20000)
		summary = str(page.locator('[data-testid="studio-settings-diagnose-summary"]').text_content() or "")
		findings = [str(x or "") for x in page.locator('[data-testid="studio-settings-diagnose-finding"]').all_text_contents()]
		report_path = work_root / "diagnostico-informe.json"
		with page.expect_download(timeout=15000) as download_info:
			page.locator('[data-testid="studio-settings-diagnose-export"]').click(timeout=10000)
		download_info.value.save_as(str(report_path))
		report = json.loads(report_path.read_text(encoding="utf-8"))
		_close_panel(page, "studio-settings-diagnose-dialog")
		context.close()
		store_after = tree_hash(copy_root)
		cli_ok: dict[str, Any] = {}
		for prefix, tid in created.items():
			code, payload, _out = _cli_json(binary, dirs[prefix], ["task", "view", tid, "--json"])
			cli_ok[prefix] = {"id": (payload or {}).get("id") if isinstance(payload, dict) else None,
			                  "title": (payload or {}).get("title") if isinstance(payload, dict) else None}
		matched = [f for f in findings if homonym_title in f and created["HOD"] in f and created["PK"] in f]
		ok = bool(
			"claves revisadas" in summary
			and matched
			and isinstance(report, dict)
			and report.get("schema") == "hodei-boards/diagnostic"
			and any(homonym_title in str(x) for x in (report.get("findings") or []))
			and store_before == store_after
			and cli_ok["HOD"]["id"] == created["HOD"]
			and cli_ok["PK"]["id"] == created["PK"]
		)
		if not ok:
			raise AssertionError(
				f"diagnostic cotejo failed summary={summary!r} findings={findings} report={report} "
				f"store_same={store_before == store_after} cli={cli_ok}"
			)
		return {
			"homonym_title": homonym_title,
			"created": created,
			"summary": summary.strip(),
			"findings": findings,
			"matched_finding": matched[0] if matched else None,
			"report": report,
			"live_store_hash_before": store_before,
			"live_store_hash_after": store_after,
			"live_store_unchanged": bool(store_before == store_after),
			"cli_readback": cli_ok,
		}

	def journey_about_classic() -> dict[str, Any]:
		context = _new_context(browser)
		page = new_page(context)
		_open_settings(page, holder["server"])
		about = page.locator('[data-testid="settings-about"]')
		about.scroll_into_view_if_needed(timeout=15000)
		page.locator('[data-testid="settings-about"] > summary').click(timeout=10000)
		page.locator('[data-testid="settings-about-mit"] > summary').click(timeout=10000)
		page.locator('[data-testid="settings-about-ofl"] > summary').click(timeout=10000)
		page.locator('[data-testid="settings-about-transitive"] > summary').click(timeout=10000)
		page.wait_for_timeout(600)
		mit_text = str(page.locator('[data-testid="settings-about-mit-text"]').text_content() or "")
		ofl_text = str(page.locator('[data-testid="settings-about-ofl-text"]').text_content() or "")
		transitive_text = str(page.locator('[data-testid="settings-about-transitive-text"]').text_content() or "")
		context.close()
		ofl_status = 0
		ofl_sha = ""
		with urllib.request.urlopen(holder["server"].address + "/legal/Geist-OFL.txt", timeout=15) as response:
			ofl_status = response.status
			ofl_body = response.read()
		ofl_sha = hashlib.sha256(ofl_body).hexdigest()
		embedded_ofl_sha = sha256_file(REPO_ROOT / "crates" / "hodei-boards" / "assets" / "web" / "Geist-OFL.txt")
		context2 = _new_context(browser, studio=False)
		page2 = new_page(context2)
		page2.goto(holder["server"].address + "/projects/hod/settings")
		page2.wait_for_selector("#projectName", timeout=30000)
		page2.wait_for_timeout(800)
		classic_studio_present = page2.locator('[data-testid="studio-settings"]').count() > 0
		classic_about_present = page2.locator('[data-testid="settings-about"]').count() > 0
		context2.close()
		ok = bool(
			"MIT License" in mit_text and "Permission is hereby granted" in mit_text
			and "SIL OPEN FONT LICENSE" in ofl_text
			and "boolbase@1.0.0" in transitive_text and "no license text shipped" in transitive_text
			and ofl_status == 200 and ofl_sha == embedded_ofl_sha
			and not classic_studio_present and classic_about_present
		)
		if not ok:
			raise AssertionError(
				f"about/classic cotejo failed mit={mit_text[:80]!r} ofl={ofl_text[:80]!r} "
				f"boolbase={'boolbase@1.0.0' in transitive_text} legal_status={ofl_status} "
				f"classic_studio={classic_studio_present} classic_about={classic_about_present}"
			)
		return {
			"mit_contains_copyright_grant": "Permission is hereby granted" in mit_text,
			"ofl_contains_sil_license": "SIL OPEN FONT LICENSE" in ofl_text,
			"transitive_contains_boolbase_line_as_delivered": "boolbase@1.0.0" in transitive_text and "no license text shipped" in transitive_text,
			"legal_ofl_http_status": ofl_status,
			"legal_ofl_sha256": ofl_sha,
			"legal_ofl_matches_embedded": bool(ofl_sha == embedded_ofl_sha),
			"classic_studio_settings_present": classic_studio_present,
			"classic_about_present": classic_about_present,
		}

	def journey_add_project_drawer() -> dict[str, Any]:
		context = _new_context(browser)
		page = new_page(context)
		_open_settings(page, holder["server"])
		page.locator('[data-testid="studio-settings-new-project"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-add-project-dialog"]', timeout=15000)
		name_visible = page.locator('[data-testid="studio-add-project-name"]').is_visible()
		page.keyboard.press("Escape")
		page.wait_for_timeout(800)
		dialog_after_escape = page.locator('[data-testid="studio-add-project-dialog"]').count()
		context.close()
		ok = bool(name_visible and dialog_after_escape == 0)
		if not ok:
			raise AssertionError(f"add drawer cotejo failed name_visible={name_visible} after_escape={dialog_after_escape}")
		return {"dialog_opened_from_settings": True, "name_field_visible": name_visible, "dialog_count_after_escape": dialog_after_escape}

	record("preferencias_grupo_y_reinicio", journey_prefs_restart)
	record("exportar_y_recuperar_aislado", journey_export_recovery)
	record("copia_guardada_local", journey_saved_copy)
	record("copias_invalidas_rechazadas", journey_invalid_copies)
	record("diagnostico_homonimas_sin_escribir", journey_diagnostic)
	record("acerca_avisos_y_clasico", journey_about_classic)
	record("alta_proyecto_desde_ajustes", journey_add_project_drawer)
	results["_state"] = state
	results["_page_errors"] = page_errors[:10]
	return results, holder["server"]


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
	"""Direct API and legal-route checks for the settings surface (HDB-315)."""
	out: dict[str, Any] = {}
	status, body = _api_request(server, "GET", "/api/workspace")
	entries = [e for e in (body.get("projects") or []) if isinstance(e, dict)] if isinstance(body, dict) else []
	out["workspace"] = {
		"http_status": status,
		"project_ids": [e.get("id") for e in entries],
		"hod_served": next((e.get("served") for e in entries if e.get("id") == "hod"), None),
	}
	status, body = _api_request(server, "GET", "/projects/hod/api/config")
	out["config"] = {"http_status": status, "project_name": body.get("projectName") if isinstance(body, dict) else None}
	for route, key, needle in (
		("/legal/Geist-OFL.txt", "legal_ofl", "SIL OPEN FONT LICENSE"),
		("/legal/NOTICE-web.md", "legal_notice", "HDB-315"),
	):
		try:
			with urllib.request.urlopen(server.address + route, timeout=15) as response:
				raw = response.read()
			out[key] = {
				"http_status": 200,
				"size_bytes": len(raw),
				"sha256": hashlib.sha256(raw).hexdigest(),
				"contains": needle in raw.decode("utf-8", errors="replace"),
			}
		except Exception as exc:  # noqa: BLE001
			out[key] = {"http_status": 0, "error": str(exc)[:200]}
	out["legal_ofl_matches_embedded"] = bool(
		out["legal_ofl"].get("sha256")
		== sha256_file(REPO_ROOT / "crates" / "hodei-boards" / "assets" / "web" / "Geist-OFL.txt")
	)
	return out


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	# Per-line strip: the first porcelain line loses its leading XY space to
	# git_text's trimming on some runs, which once produced a false breach.
	lines = [line.strip() for line in raw.splitlines() if "compat/evidence/hdb-315" not in line]
	return "\n".join(lines)


EXCEPTIONS = [
    "Regiones: settings/oscuro/compacto cortan el area de trabajo del prototipo (#workspace) bajo la cabecera Studio; diagnostico corta solo el panel lateral medido. El grupo Acerca de y avisos legales y el formulario clasico de configuracion se renderizan bajo los tres grupos del prototipo; su acceso se ejercita en el recorrido acerca_avisos_y_clasico. El rail (R9-02) y la cabecera (R9-03) no entran, y workspace no entra en el cotejo de bordes porque su altura difiere por construccion (como en HDB-313 multi). En compacto a 1440x900 el grupo resto_region (1648 px) es la caja Acerca de asomando al pie de la region: la caja de copia termina en y=835,83 y la region en y=900, asi que el borde superior y el titulo de Acerca de se comparan contra el fondo del prototipo (medido por landmarks; en settings/oscuro a 1440 la caja queda bajo el pliegue y resto_region es 0). A 390x844 entran en region los botones Diagnostico local y Guardar copia de preferencias completos y Recuperar copia local parcialmente (su rect empieza en y=819,2 y la region termina en 844); Exportar preferencias y Restablecer preferencias quedan bajo el pliegue (0 px).",
    "Dato honesto frente a laboratorio (grupo de proyecto): la linea real es el directorio del proyecto servido (project-hod, slice linea_proyecto: 1186 px en claro y 1206 px en oscuro en los tres tamanos) sin equipo, porque el servidor Rust no guarda un campo de equipo por proyecto; el prototipo muestra Rubentxu/hodei-boards y Plataforma.",
    "Grupo de copia honesto (principal causa numerica en settings/oscuro/compacto): el prototipo habla de datos del laboratorio (Datos del laboratorio, Guardar punto de restauracion, Exportar espacio JSON, Restablecer ejemplos); el candidato declara el alcance real de preferencias de este navegador (Copia y recuperacion, Guardar copia de preferencias, Exportar preferencias, Restablecer preferencias) y declara que recuperar no sustituye la copia de seguridad del servidor. Las etiquetas igualables sin mentir ya igualan al prototipo (Diagnostico local: slice residual de icono 30 px; Recuperar copia local: 4 px) y el icono de densidad es el rows-3 del prototipo (slice 0, antes 211 px). Descomposicion medida en 1440x900 (settings): caja_copia 7715 px (titulo y parrafo), btn_guardar_copia 1168, btn_exportar 976, btn_restablecer 1039 (glifos; el color rojo claro (198,61,71) ya aplica, 437 px rojizos candidatos frente a 391 de la referencia) y linea_proyecto 1186; total 1,196 %. En oscuro 1440: 1,204 % con los mismos grupos. En compacto 1440: 1,359 % (los mismos grupos mas resto_region 1648 de la excepcion de region). En 390x844 la misma descomposicion sobre una region menor da 3,527 % en settings (caja_copia 7863, linea_proyecto 1186, btn_guardar_copia 1168; exportar y restablecer bajo el pliegue a 0 px). Bordes a 0,0 px y planos a 0 en los 12 casos: el exceso es texto honesto, no geometria. El parrafo de alcance ocupa 1 linea a 1440, 2 a 1280 y 4 a 390 en ambos lados (copy_line 20,72/41,44/82,88 px medidos tras el parche 0047).",
    "Hover en la captura oscura del prototipo: la referencia oscuro muestra el boton Cambiar tema con fondo tint (estado hover de la captura de referencia, al activar el tema). El candidato reproduce ese estado con hover real sobre el boton antes de capturar; el slice btn_tema queda a 0 px en oscuro 1440 y los planos a 0 en los tres tamanos (medido, no presupuesto).",
    "Paneles sin referencia en Visual.csv: el panel de recuperacion (selector de archivo, contenido y copia guardada) no tiene estado R9-25 comparable y no entra en ninguna region; se ejercita en los recorridos de exportacion, copia guardada y copias invalidas. El panel de diagnostico si compara (estado diagnostico, PASS en los tres tamanos: resumen 58 px por las cifras reales de claves, hallazgos 741 px por el texto vacio honesto y nota 1973/1571 px por el texto de lectura).",
]






def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB315 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB315 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB315 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb315-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-315",
		"alcance": "R9-25 conservar preferencias, diagnostico y avisos legales Studio (ajustes por grupos, copia de preferencias validada y diagnostico de claves sin escribir)",
		"metodo": {
			"regions": "settings/oscuro/compacto = prototype #workspace rect (main area below the Studio topbar: desktop x from rail edge, mobile full width from y=100) cut from measured prototype rects; diagnostico = measured prototype side-panel rect (desktop x from panel edge, mobile full viewport; dimmed settings excluded)",
			"bands": "settings: cabecera/proyecto/preferencias/copia; diagnostico: cabecera/resumen/contenido, cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile",
			"flats": f"median RGB patches within +/-{FLAT_TOLERANCE} per channel at landmark-derived points",
			"journeys": "real mouse/keyboard travel in Playwright against the Rust workspace server: theme/density/actor toggles plus classic project-group save survive a server restart (UI plus /api/config readback), preferences export scanned for secrets/paths/other-project data then rehearsed in an isolated browser profile with the live store hash unchanged, saved-copy recovery, five invalid copies rejected without writes or confirmation, homonym-title diagnostic with report download and store hash unchanged, About/legal notices opened with /legal routes checked, classic settings fallback, add-project drawer from settings",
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
			"r9_25_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-25"),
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
				spage.goto(server1.address + "/projects/hod/settings")
				spage.wait_for_selector('[data-testid="studio-settings"]', timeout=30000)
				spage.wait_for_timeout(900)
				candidate_styles = spage.evaluate(
					"""() => { const box = document.querySelector('.studio-settings-box'); const ws = document.querySelector('.studio-settings-workspace'); const cs = box ? getComputedStyle(box) : null; const wcs = ws ? getComputedStyle(ws) : null; return {box_padding: cs ? cs.padding : null, box_radius: cs ? cs.borderRadius : null, box_bg: cs ? cs.backgroundColor : null, workspace_padding: wcs ? wcs.padding : null}; }"""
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
		if not all(d["ok"] for d in determinism) or len(determinism) != 12:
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
			and negatives_api.get("config", {}).get("http_status") == 200
			and negatives_api.get("legal_ofl", {}).get("contains")
			and negatives_api.get("legal_ofl_matches_embedded")
			and negatives_api.get("legal_notice", {}).get("contains")
		)


		if negatives_api and not api_ok:
			integrity_failures.append(f"API negatives failed: {negatives_api}")
		receipt["negatives_api"] = negatives_api
		receipt["exceptions"] = EXCEPTIONS
		receipt["not_run"] = [
		"lector de pantalla real (sin SR en el entorno; queda la evidencia de foco/teclado/ARIA de los recorridos)",
		"dialogo nativo de archivos del sistema operativo (la recuperacion por archivo se ejercita con set_input_files de Playwright sobre el input real; el dialogo del SO no esta disponible en el arnes)",
		"servidor en modo hosted (los recorridos usan el servidor local del binario Rust; el alcance de preferencias es del navegador en ambos modos)",
	]
		receipt["risks"] = [
		"Las preferencias viven solo en el navegador (localStorage): borrar los datos del sitio las pierde, y la copia exportada es el alcance permitido para conservarlas; no hay preferencias de servidor que reiniciar ni segundo almacen.",
		"La recuperacion de preferencias es optativa y acotada a este navegador: nunca reemplaza datos de proyectos ni sustituye la copia de seguridad del servidor, y asi se declara en la UI y en el dialogo de confirmacion.",
		"El diagnostico de claves cubre claves completas repetidas y titulos homonimos entre proyectos servidos leidos por la API; no reproduce los controles internos del prototipo (dependencias, evidencias o reservas) porque no forman parte de la superficie de claves de R9-25.",
		"La linea de proyecto muestra el directorio real sin equipo porque Rust no persiste equipo por proyecto; no se simula el equipo del prototipo.",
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
			"settings, dark, compact and diagnostic regions within R9-25 tolerances and journeys pass"
			if product_pass else
			"settings/diagnostico/oscuro/compacto diverges from Studio or a journey failed; see visual cases, journeys and exceptions (element_slices decompose each region)"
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
		print(f"HDB315 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB315 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB315 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB315 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0



def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB315-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-315", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb315-selftest-") as tmp:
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

		with tempfile.TemporaryDirectory(prefix="hdb315-region-") as tmp:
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
			ok_same = region_compare312(ref_p, same_p, (0, 0, 400, 200), "diagnostico")
			ok_shift = region_compare312(ref_p, shifted_p, (0, 0, 400, 200), "diagnostico")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			land = {
			"panel": {"x": 0, "y": 0, "w": 400, "h": 200},
			"summary": {"x": 20, "y": 20, "w": 40, "h": 20},
		}
			ok_sliced = region_compare312(ref_p, sliced_p, (0, 0, 400, 200), "diagnostico", None, land, land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-resumen", groups.get("resumen", {}).get("pixels_over") == 800, str(groups.get("resumen", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
		       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB315-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB315-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB315-SELFTEST result: PASS")
	return 0



def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB315-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB315-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB315-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB315-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-25 preferences, diagnostic and legal notices harness and receipt (HDB-315).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB315_KIT", "/tmp/muse-r9-PeScm1")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-315")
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
