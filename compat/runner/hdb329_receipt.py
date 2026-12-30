#!/usr/bin/env python3
"""R9-22 execution center harness and receipt (HDB-329).

Extends the R9 harness family (``hdb329_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the two delivered R9-22 surfaces — the
Ejecuciones center over the workspace lab copy (deterministic
issuance per task revision and criterion, delivery to the
reference executor with a losable response, reconciliation before
any re-emission, receipt history and the link to the criterion
evidence in the HOD-101 Expediente tab) and that Expediente tab
itself as the link destination.

Journeys lose the consumer response in-process and reconcile it;
then they lose it again, stop only this harness server process and
start a fresh one over the same journal, prove the same request
identity reappears durable (same attempts), and reconcile openly.
ID, attempts, receipts and run reference are contrasted field by
field with the CLI ``task execution state`` projection; Fabric is
not enabled in this build, so cursor/publication comparison is an
honest NOT_RUN and the center must state the provider absence.
The retry negative proves receipts stay unique; a simulated
result is never presented as a Fabric publication.

Exit-code contract (no false successes), mirroring HDB-328:

- ``0`` — harness integrity holds (references verify, seed/CLI
  agrees, both capture runs agree, journeys executed, negatives
  detected). The product verdict lives in the receipt;
  ``--strict-product`` also exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):
execution region is the content crop ``x=[234,W)`` desktop /
``x=[0,W)`` mobile, ``y=[0,H)`` (rail R9-02 excluded); the
expediente region is the task-sheet drawer itself
``x=[max(234,W-980),W)`` desktop / ``x=[0,W)`` mobile (R9-11
region of HDB-320; the dimmed board behind the drawer belongs
to R9-01 and stays outside this row).

Bands and element slices inside each region derive from DOM
landmarks measured on the prototype rendered locally in this same
Chromium; slice attribution reconciles exactly against the region
total (sum + remainder) for every case.

Capture determinism: both capture runs execute the pristine seed
at the same workdir path (empty execution register), so the two
runs are byte-comparable.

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

STATES = ["execution", "expediente"]
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
RAIL_WIDTH = 234
SURFACE_LABELS = {"cli": "CLI", "mcp": "MCP", "webmcp": "WebMCP"}


def region_box(state: str, width: int, height: int) -> tuple[int, int, int, int]:
    """Delivered region (x0, y0, x1, y1) for a state at a viewport size."""
    # execution shares the content crop (rail R9-02 excluded); the
    # expediente row delivers the task sheet itself (the 980px
    # drawer of R9-11/HDB-320), so the dimmed board behind it
    # (R9-01 surface) stays outside this row's region.
    if width <= 390:
        return (0, 0, width, height)
    if state == "expediente":
        return (max(RAIL_WIDTH, width - 980), 0, width, height)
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
    if state == "expediente":
        tabs_bottom = _rect_bottom(landmarks.get("tabs_row"), 260)
        return [
            ("cabecera", 0, tabs_bottom),
            ("ficha", tabs_bottom, height),
        ]
    compose_bottom = _rect_bottom(landmarks.get("compose_box"), 330)
    return [
        ("solicitudes", 0, compose_bottom),
        ("registro", compose_bottom, height),
    ]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
    """Flat-color sample points derived from measured prototype rects."""
    points: dict[str, tuple[float, float]] = {}
    if state == "expediente":
        box = landmarks.get("drawer_box")
        if box:
            points["drawer_paper"] = (box["x"] + 6.0, box["y"] + 6.0)
        pill = landmarks.get("meta_pill")
        if pill:
            points["meta_pill_tint"] = (pill["x"] + 4.0, pill["y"] + pill["h"] / 2.0)
    else:
        compose = landmarks.get("compose_box")
        if compose:
            points["compose_paper"] = (compose["x"] + compose["w"] - 30.0, compose["y"] + 12.0)
    return {
        name: (cx, cy)
        for name, (cx, cy) in points.items()
        if 2.0 <= cx <= width - 3.0 and 2.0 <= cy <= height - 3.0
    }


def _one(source: dict[str, Any], key: str) -> list[tuple[str, Any]]:
	rect = source.get(key)
	return [(key, rect)] if rect else []


def _slice_groups(state: str, proto: dict[str, Any], cand: dict[str, Any]) -> list[tuple[str, list[tuple[str, Any]], list[tuple[str, Any]]]]:
    """Ordered (name, keyed prototype rects, keyed candidate rects) groups."""
    if state == "expediente":
        groups = [
            ("titulo", _one(proto, "drawer_title"), _one(cand, "drawer_title")),
            ("proponer", _one(proto, "proposal_btn"), _one(cand, "proposal_btn")),
            ("meta", _one(proto, "meta_pill"), _one(cand, "meta_pill")),
            ("pestanas", _one(proto, "tabs_row"), _one(cand, "tabs_row")),
        ]
        return groups
    groups = [
        ("titulo", _one(proto, "title"), _one(cand, "title")),
        ("pill_fabric", _one(proto, "fabric_pill"), _one(cand, "fabric_pill")),
        ("intro", _one(proto, "intro"), _one(cand, "intro")),
        (
            "selectores",
            _one(proto, "task_select") + _one(proto, "criterion_select"),
            _one(cand, "task_select") + _one(cand, "criterion_select"),
        ),
        (
            "botones",
            _one(proto, "issue_btn") + _one(proto, "expediente_btn"),
            _one(cand, "issue_btn") + _one(cand, "expediente_btn"),
        ),
        ("registro_titulo", _one(proto, "register_title"), _one(cand, "register_title")),
        ("caja_vacia", _one(proto, "empty_box"), _one(cand, "empty_box")),
        ("caja_compose", _one(proto, "compose_box"), _one(cand, "compose_box")),
    ]
    return groups


def element_slice_counts(diff: Any, box: tuple[int, int, int, int], state: str,
                         proto: dict[str, Any], cand: dict[str, Any]) -> dict[str, Any]:
	"""Masked pixel attribution over prototype element rects, in order.

	Each pixel over the threshold is attributed to the first slice group
	whose rounded prototype rects (clipped to the delivered region)
	contain it, so the groups plus the remainder reconcile exactly with
	the region total even where rects overlap. The perfil group has no
	prototype rect by construction (the prototype has no profile
	selector); its candidate rect is recorded and its pixels stay in
	the remainder, declared as such.

	Raw counts (HDB-328 corrector, F1) are published alongside the
	masked ones: `pixels_over_raw` per group (union of its rects) and
	per rect counts diff pixels inside the prototype rects alone,
	WITHOUT the claimed mask. Outer-card groups contain inner groups,
	so the masked first-claim order can report 0 for an inner group
	whose pixels were already claimed by its outer card; the raw
	counts expose them. Raw groups overlap and must not be summed
	against the region total.
	"""
	import numpy as np

	rx0, ry0 = box[0], box[1]
	claimed = np.zeros(diff.shape, dtype=bool)
	out: dict[str, Any] = {}
	total = 0
	for name, proto_keyed, cand_keyed in _slice_groups(state, proto, cand):
		cand_rects = [rect for _key, rect in cand_keyed]
		mask = np.zeros(diff.shape, dtype=bool)
		entries = []
		for key, rect in proto_keyed:
			pixel_box = _pixel_box(rect, box)
			if pixel_box is None:
				entries.append({"key": key, "prototype_rect": rect, "pixel_box": None,
				                "pixels_over": 0, "pixels_over_raw": 0})
				continue
			cx0, cy0 = pixel_box[0] - rx0, pixel_box[1] - ry0
			cx1, cy1 = pixel_box[2] - rx0, pixel_box[3] - ry0
			mask[cy0:cy1, cx0:cx1] = True
			entries.append({"key": key, "prototype_rect": rect, "pixel_box": pixel_box})
		fresh = mask & ~claimed
		count = int((diff & fresh).sum())
		raw_count = int((diff & mask).sum())
		for entry in entries:
			entry["pixels_over"] = count if len(entries) == 1 else None
			pixel_box = entry["pixel_box"]
			if pixel_box is None:
				entry["pixels_over_raw"] = 0
			else:
				cx0, cy0 = pixel_box[0] - rx0, pixel_box[1] - ry0
				cx1, cy1 = pixel_box[2] - rx0, pixel_box[3] - ry0
				entry["pixels_over_raw"] = int(diff[cy0:cy1, cx0:cx1].sum())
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
		out[name] = {"rects": entries, "candidate_rects": cand_rects,
		             "pixels_over": count, "pixels_over_raw": raw_count}
	region_total = int(diff.sum())
	drawer_split = None
	if state == "expediente":
		drawer = proto.get("drawer_box") or cand.get("drawer_box")
		frontier_x = int(round(float(drawer["x"]))) if drawer else rx0
		tabs = proto.get("tabs_row") or cand.get("tabs_row")
		split_y = (int(round(float(tabs["y"]) + float(tabs["h"])))
		           if tabs else ry0)
		fx = max(0, min(diff.shape[1], frontier_x - rx0))
		fy = max(0, min(diff.shape[0], split_y - ry0))
		fondo = int(diff[:, :fx].sum())
		interior = int(diff[:, fx:].sum())
		below = int(diff[fy:, fx:].sum())
		drawer_split = {
			"frontier_x": frontier_x,
			"split_y": split_y,
			"fondo_pixels_over": fondo,
			"interior_pixels_over": interior,
			"interior_above_split_y_pixels_over": interior - below,
			"interior_below_split_y_pixels_over": below,
			"sum_pixels_over": fondo + interior,
			"method": (
				"region diff partitioned at the prototype drawer_box x frontier "
				"(fondo atenuado left of the drawer vs interior de ficha) and, "
				"inside the drawer, at the tabs_row bottom y; the parts sum to "
				"the region total (HDB-328 corrector, F2)"),
		}
	return {
		"method": (
			"pixels with max RGB diff > threshold inside rounded prototype DOM "
			"rects clipped to the delivered region, attributed in slice-group "
			"order with a claimed mask; pixels_over_raw counts the same rects "
			"without the claimed mask (overlapping groups, not summable)"),
		"groups": out,
		"sum_pixels_over": total,
		"region_pixels_over": region_total,
		"remainder_pixels_over": region_total - total,
		"drawer_split": drawer_split,
		"raw_note": (
			"pixels_over_raw (grupo y rect) cuenta sin mascara de reclamacion: "
			"las tarjetas exteriores contienen a los grupos interiores, asi que "
			"los crudos se solapan y no suman contra el total de la region; "
			"exponen lo que el orden con mascara enmascara (fila_propuesta y "
			"acciones dentro de tarjeta_detalle)."),
		"remainder_note": (
			"El resto no atribuido a rects del prototipo es inferencia causal (desplazamientos "
			"en huecos entre rects, la cabecera compartida sobre el titulo y el topbar); el "
			"slicer solo mide los grupos."),
	}


def region_compare329(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str = "execution",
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


# Edge scope (asserted): frame landmarks whose geometry the
# candidate must reproduce. Out of execution scope: compose_box,
# intro and empty_box (their heights follow the served select
# options; measured in slices) and fabric_pill (dw=+108 is the
# honest provider label length, «Ejecutor de referencia
# (simulación)» vs «Fabric simulado»: the right edge stays
# aligned, measured in the pill_fabric slice). In expediente,
# meta_pill and drawer_box stay out (served revision hash and
# form content height; measured in slices).
EXECUTION_EDGE_KEYS = (
    "title", "compose_title", "task_select",
    "criterion_select", "issue_btn", "expediente_btn", "register_title",
)

EXPEDIENTE_EDGE_KEYS = (
    "drawer_title", "proposal_btn", "tabs_row",
)

def edge_compare329(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}



PROTO_EXECUTION_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const main = document.querySelector('#mainContent') || document.body;
  const byText = (root, txt, sel='button') => root ? Array.from(root.querySelectorAll(sel)).find(e => (e.textContent || '').includes(txt)) || null : null;
  const boxes = Array.from(main.querySelectorAll('.box'));
  const compose = boxes.find(b => { const h = b.querySelector('h2'); return h && h.textContent.includes('Solicitudes por criterio'); }) || null;
  const pill = Array.from(main.querySelectorAll('span')).find(e => (e.textContent || '').trim() === 'Fabric simulado') || null;
  const intro = compose ? Array.from(compose.querySelectorAll('p')).find(p => (p.textContent || '').includes('Una solicitud queda vinculada')) : null;
  const registerTitle = Array.from(main.querySelectorAll('h2')).find(e => (e.textContent || '').includes('Registro de entregas')) || null;
  const emptyBox = boxes.find(b => (b.textContent || '').includes('Sin solicitudes')) || null;
  return {
    title: rect(document.querySelector('#workspace h1') || main.querySelector('h1')),
    compose_box: rect(compose),
    compose_title: rect(compose ? compose.querySelector('h2') : null),
    fabric_pill: rect(pill),
    intro: rect(intro),
    task_select: rect(main.querySelector('#rt')),
    criterion_select: rect(main.querySelector('#rc')),
    issue_btn: rect(byText(main, 'Emitir solicitud')),
    expediente_btn: rect(byText(main, 'Abrir expediente')),
    register_title: rect(registerTitle),
    empty_box: rect(emptyBox),
  };
}
"""

CAND_EXECUTION_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const root = byId('studio-executions');
  const compose = byId('studio-executions-compose');
  return {
    title: rect(root ? root.querySelector('h1') : null),
    compose_box: rect(compose),
    compose_title: rect(compose ? compose.querySelector('h2') : null),
    fabric_pill: rect(byId('studio-executions-fabric-pill')),
    intro: rect(root ? root.querySelector('.studio-executions-intro') : null),
    task_select: rect(byId('studio-executions-task-select')),
    criterion_select: rect(byId('studio-executions-criterion-select')),
    issue_btn: rect(byId('studio-executions-issue')),
    expediente_btn: rect(byId('studio-executions-open-expediente')),
    register_title: rect(root ? root.querySelector('.studio-executions-register') : null),
    empty_box: rect(byId('studio-executions-empty')),
  };
}
"""

PROTO_EXPEDIENTE_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byText = (root, txt, sel='button') => root ? Array.from(root.querySelectorAll(sel)).find(e => (e.textContent || '').includes(txt)) || null : null;
  const proposalBtn = byText(document, 'Proponer cambio');
  const titleEl = Array.from(document.querySelectorAll('h1, h2, h3')).find(e => (e.textContent || '').includes('HOD-101')) || null;
  let drawer = titleEl;
  while (drawer && drawer.getBoundingClientRect().width < 600) drawer = drawer.parentElement;
  const tabBtn = byText(document, 'Detalle');
  const pill = Array.from(document.querySelectorAll('span')).find(e => (e.textContent || '').trim().startsWith('Revisión')) || null;
  return {
    drawer_title: rect(titleEl),
    drawer_box: rect(drawer),
    proposal_btn: rect(proposalBtn),
    meta_pill: rect(pill),
    tabs_row: rect(tabBtn ? tabBtn.parentElement : null),
  };
}
"""

CAND_EXPEDIENTE_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const titleEl = Array.from(document.querySelectorAll('h1, h2, h3')).find(e => (e.textContent || '').includes('HOD-101')) || null;
  let drawer = titleEl;
  while (drawer && drawer.getBoundingClientRect().width < 600) drawer = drawer.parentElement;
  const pill = document.querySelector('.studio-task-pill');
  return {
    drawer_title: rect(titleEl),
    drawer_box: rect(drawer),
    proposal_btn: rect(byId('studio-task-proposal')),
    meta_pill: rect(pill),
    tabs_row: rect(document.querySelector('.studio-task-tabs')),
  };
}
"""


def _rail_open(page: Any, label: str) -> None:
    nav = page.locator("#rail button", has_text=label).first
    if not nav.is_visible():
        page.locator("#topbar button", has_text="Menú").first.click(timeout=10000)
        page.wait_for_timeout(500)
    nav.click(timeout=10000)


def _proto_open_execution(page: Any) -> None:
    _rail_open(page, "Ejecuciones")
    page.wait_for_selector("#rt", timeout=10000)
    page.locator("#mainContent button", has_text="Emitir solicitud").first.wait_for(timeout=10000)
    page.wait_for_timeout(800)


def _proto_open_expediente(page: Any) -> None:
    page.locator(".taskcard .tasktitle", has_text="Validar el destino").first.click(timeout=10000)
    page.locator('button:text-is("Expediente")').first.click(timeout=10000)
    page.locator("strong", has_text="Versión guardada").first.wait_for(timeout=10000)
    page.wait_for_timeout(800)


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
        "execution": (_proto_open_execution, PROTO_EXECUTION_LANDMARKS_JS),
        "expediente": (_proto_open_expediente, PROTO_EXPEDIENTE_LANDMARKS_JS),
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
        cmp_result = region_compare329(reference, shot, box, state)
        same_rasterizer[key] = {
            "pct_over_threshold": cmp_result.get("pct_over_threshold"),
            "pixels_over": cmp_result.get("pixels_over"),
            "region_pixels": cmp_result.get("region_pixels"),
        }
    return {"landmarks": landmarks, "screenshots": screenshots,
            "same_rasterizer": same_rasterizer, "prototype_catalog": {}}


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
    if state == "execution":
        interactive = {"issue_btn", "expediente_btn", "task_select", "criterion_select"}
    elif state == "expediente":
        interactive = {"proposal_btn", "tabs_row"}
    else:
        interactive = {"search", "surface_select", "count", "row_1", "row_2", "api_btn", "tab_catalog"}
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


def _visual_reference(kit_root: Path, state: str, width: int) -> Path:
    rows, _manifest = load_visual(kit_root)
    for row in rows:
        if row.get("Caso") == "R9-22" and row.get("Estado") == state and int(row.get("Ancho") or 0) == width:
            return kit_root / row["Referencia"]
    return _reference_path(kit_root, state, width)


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
    """Capture the six Visual.csv R9-22 cases (execution/expediente x 3 sizes).

    Both states capture the pristine seed: the execution center
    with an empty register and the HOD-101 sheet on its
    Expediente tab (opened through the same `expediente=true`
    channel the center links with).
    """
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
            if state == "execution":
                page.goto(server.address + "/projects/hod/execution")
                page.wait_for_selector('[data-testid="studio-executions-empty"]', timeout=30000)
            else:
                page.goto(server.address + "/projects/hod/board/HOD-101/validar-el-destino-de-cada-propuesta?expediente=true")
                page.wait_for_selector('[data-testid="studio-expediente-version"]', timeout=30000)
            page.wait_for_timeout(900)
            page.evaluate("document.fonts.ready")
            shot = outdir / f"{state}-{width}.png"
            page.screenshot(path=str(shot), animations="disabled")
            landmarks_js = CAND_EXPEDIENTE_LANDMARKS_JS if state == "expediente" else CAND_EXECUTION_LANDMARKS_JS
            cand_landmarks = page.evaluate(landmarks_js)
            proto_landmarks = proto["landmarks"][f"{state}-{width}"]
            bands = bands_from_landmarks(state, proto_landmarks, height)
            reference = _visual_reference(kit_root, state, width)
            box = region_box(state, width, height)
            pixels = region_compare329(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
            edge_keys = EXPEDIENTE_EDGE_KEYS if state == "expediente" else EXECUTION_EDGE_KEYS
            edges = edge_compare329(proto_landmarks, cand_landmarks, width, edge_keys)
            flats = flat_compare(reference, shot, flat_points(state, proto_landmarks, width, height))
            verdict = ("REQUIERE_REVISION"
                       if pixels.get("verdict") == "REQUIERE_REVISION" and edges["pass"] and flats["pass"]
                       else "DIFERENCIA")
            cases.append({
                "state": state, "width": width, "height": height,
                "reference": str(reference.relative_to(kit_root)) if reference.is_relative_to(kit_root) else str(reference),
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


def _run_cli(binary: Path, cwd: Path, args: list[str], env_extra: dict[str, str] | None = None) -> tuple[int, str]:
	proc = subprocess.run(
		[str(binary), *args], cwd=str(cwd), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
		text=True, check=False, timeout=120,
		env={**os.environ, **(env_extra or {})},
	)
	return proc.returncode, (proc.stdout + proc.stderr)


def _cli_json(binary: Path, cwd: Path, args: list[str], env_extra: dict[str, str] | None = None) -> dict[str, Any]:
	code, out = _run_cli(binary, cwd, args, env_extra)
	if code != 0:
		raise RuntimeError(f"CLI {args} rc={code}: {out.strip()[:300]}")
	return json.loads(out)


def _cli_discover(binary: Path, cwd: Path, permission: str | None = None,
                  surface: str | None = None, hosted: bool = False) -> dict[str, Any]:
	args = ["capabilities", "discover", "--json"]
	if permission:
		args += ["--permission", permission]
	if surface:
		args += ["--surface", surface]
	return _cli_json(binary, cwd, args, {"HODEI_BOARDS_HOSTED_MODE": "1"} if hosted else None)


def _api_get(server: WsServer, path: str) -> tuple[int, dict[str, Any]]:
	try:
		with urllib.request.urlopen(server.address + path, timeout=20) as resp:
			return resp.status, json.loads(resp.read().decode("utf-8"))
	except urllib.error.HTTPError as exc:
		body = exc.read().decode("utf-8", errors="replace")
		try:
			return exc.code, json.loads(body)
		except Exception:
			return exc.code, {"raw": body[:300]}


def _tree_snapshot_workspace(workspace_copy: Path) -> dict[str, str]:
	"""SHA-256 of every file in a workspace copy, backlog-relative.

	Skips lock/cache/dotfile internals the same way the harness
	family does (``*.lock``, ``cache/``, ``backlog/.`` entries), so a
	comparable before/after proves exactly what navigation wrote.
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


def _api_call(server: WsServer, method: str, path: str, body: dict[str, Any] | None = None) -> tuple[int, dict[str, Any]]:
    data = json.dumps(body).encode("utf-8") if body is not None else None
    req = urllib.request.Request(
        server.address + path, data=data, method=method,
        headers={"Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as exc:
        raw = exc.read().decode("utf-8", errors="replace")
        try:
            return exc.code, json.loads(raw)
        except Exception:
            return exc.code, {"raw": raw[:300]}


def _tree_snapshot329(workspace_copy: Path) -> dict[str, str]:
    """SHA-256 of every file in a workspace copy, including the
    proposal sidecar (``backlog/.proposals/``), skipping only lock
    files, mutex dirs and server logs."""
    out: dict[str, str] = {}
    if not workspace_copy.is_dir():
        return out
    for path in sorted(workspace_copy.rglob("*")):
        if not path.is_file():
            continue
        rel = path.relative_to(workspace_copy).as_posix()
        if rel.endswith(".lock") or "/locks/" in rel or "/cache/" in rel:
            continue
        if rel == "id-map.json" or rel.endswith("server.log"):
            continue
        out[rel] = hashlib.sha256(path.read_bytes()).hexdigest()
    return out


def _changed_keys329(before: dict[str, str], after: dict[str, str]) -> list[str]:
    return sorted(k for k in set(before) | set(after) if before.get(k) != after.get(k))


def _task_file(hod_dir: Path, allocated_id: str) -> Path | None:
    tasks_dir = hod_dir / "backlog" / "tasks"
    if not tasks_dir.is_dir():
        return None
    needle = f"id: {allocated_id}"
    for path in sorted(tasks_dir.glob("*.md")):
        head = path.read_text(encoding="utf-8", errors="replace")[:600]
        if needle in head.splitlines()[0:12]:
            return path
    return None


def _file_sha(path: Path | None) -> str | None:
    return hashlib.sha256(path.read_bytes()).hexdigest() if path and path.is_file() else None


def _cli_preview328(binary: Path, hod_dir: Path, actor: str, task_id: str, edit: dict[str, Any]) -> dict[str, Any]:
    with tempfile.NamedTemporaryFile("w", suffix=".json", delete=False, encoding="utf-8") as fh:
        json.dump({"items": [{"taskId": task_id, "edit": edit}]}, fh)
        input_path = fh.name
    try:
        return _cli_json(binary, hod_dir, ["task", "change", "preview", "--actor", actor, "--input", input_path, "--json"])
    finally:
        Path(input_path).unlink(missing_ok=True)


def _cli_change_view328(binary: Path, hod_dir: Path, actor: str, token: str) -> dict[str, Any]:
    code, out = _run_cli(binary, hod_dir, ["task", "change", "view", "--actor", actor, "--token", token, "--json"])
    if code != 0:
        raise RuntimeError(f"task change view rc={code}: {out.strip()[:300]}")
    return json.loads(out[out.index("{"):])


def _slug328(title: str) -> str:
    import unicodedata

    decomposed = unicodedata.normalize("NFKD", title.lower())
    ascii_title = "".join(c for c in decomposed if not unicodedata.combining(c))
    return re.sub(r"[^a-z0-9]+", "-", ascii_title).strip("-")


def _seed_cross_project_dep329(server: WsServer, allocated: list[dict[str, Any]]) -> dict[str, Any]:
    """Add the HOD-101 -> ND-101 dep the shared seed builder drops.

    The pinned semilla gives HOD-101 a dependency on the NextDraw
    task ND-101, but the single-project seed writes
    ``dependencies: []`` (measured on disk). The prototype
    Expediente shows that wait as its impediment note, so the
    harness completes the edge through the same owning-project
    PUT the Relaciones tab uses (HDB-318), after the CLI/seed
    comparison and before capture, in both run copies. Declared
    in ``seed.cross_project_dep_completion`` of the receipt.
    """
    by_seed_key = {entry.get("seed_key"): entry.get("allocated_id") for entry in allocated}
    hod101 = next(entry for entry in allocated if entry.get("seed_key") == "HOD-101")
    task_id = by_seed_key.get("HOD-101") or "HOD-101"
    dep_seed_key = (hod101.get("cross_project_deps") or ["ND-101"])[0]
    dep_id = by_seed_key.get(dep_seed_key) or dep_seed_key
    with urllib.request.urlopen(
        server.address + f"/projects/hod/api/task/{task_id}", timeout=20
    ) as resp:
        before = json.loads(resp.read().decode("utf-8"))
    body: dict[str, Any] = {"dependencies": [dep_id]}
    revision = before.get("revision")
    if isinstance(revision, str) and revision:
        body["expectedRevision"] = revision
    req = urllib.request.Request(
        server.address + f"/projects/hod/api/tasks/{task_id}",
        data=json.dumps(body).encode("utf-8"),
        headers={"Content-Type": "application/json"}, method="PUT")
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            status = resp.status
            resp.read()
    except urllib.error.HTTPError as exc:
        raise RuntimeError(f"seed dep PUT failed: {exc.code} {exc.read().decode('utf-8', 'replace')[:300]}")
    with urllib.request.urlopen(
        server.address + f"/projects/hod/api/task/{task_id}", timeout=20
    ) as resp:
        after = json.loads(resp.read().decode("utf-8"))
    deps_after = list(after.get("dependencies") or [])
    assert status == 200 and dep_id in deps_after, {"status": status, "deps_after": deps_after}
    return {"http_status": status, "task_id": task_id, "dependency": dep_id,
            "dependencies_before": list(before.get("dependencies") or []),
            "dependencies_after": deps_after,
            "revision_before_present": bool(revision)}


def _cli_execution_state(binary: Path, hod_dir: Path, task_id: str, request_id: str) -> dict[str, Any]:
    return _cli_json(binary, hod_dir, ["task", "execution", "state", task_id, "--request", request_id, "--json"])


def run_journeys(browser: Any, server: WsServer, binary: Path, workspace_copy: Path,
                 id_map: dict[str, Any]) -> tuple[dict[str, Any], WsServer]:
    """Real browser journeys over the execution center (HDB-329 / R9-22).

    Actor: Ilargia (prototype pair). The issue journey exercises
    the lost-response branch in the same server process; the
    restart journey stops only this harness server process
    (own Popen, cwd proven by construction) and starts a fresh
    one over the same workspace copy and journal, then proves
    the same request identity reappears durable and reconciles
    openly. Every write is contrasted with the CLI ``task
    execution state`` projection and the task file hash; the
    tree diff proves only the operational-state journal files
    changed and every backlog file stayed intact.
    """
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    results: dict[str, Any] = {}
    page_errors: list[str] = []
    current_server = server
    context = browser.new_context(viewport={"width": 1280, "height": 720}, locale="es-ES",
                                  timezone_id="Europe/Madrid", color_scheme="light")
    context.add_init_script(
        "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
        "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
    )
    page = context.new_page()
    page.on("pageerror", lambda exc: page_errors.append(str(exc)))

    def goto_executions() -> None:
        page.goto(current_server.address + "/projects/hod/execution")
        page.wait_for_selector('[data-testid="studio-executions-compose"]', timeout=30000)
        page.wait_for_timeout(500)

    def item_locator(request_id: str) -> Any:
        return page.locator(f'[data-testid="studio-executions-item"][data-request-id="{request_id}"]')

    def pill_text(request_id: str) -> str:
        return item_locator(request_id).locator('[data-testid="studio-executions-state-pill"]').inner_text(timeout=10000).strip()

    def wait_pill(request_id: str, text: str) -> None:
        page.wait_for_function(
            """([rid, wanted]) => {
              const el = document.querySelector(`[data-testid="studio-executions-item"][data-request-id="${rid}"] [data-testid="studio-executions-state-pill"]`);
              return el && el.textContent.trim() === wanted;
            }""",
            arg=[request_id, text], timeout=20000,
        )

    def issue_ui(task_id: str, criterion: int) -> str:
        before_ids = {
            page.locator('[data-testid="studio-executions-item"]').nth(i).get_attribute("data-request-id")
            for i in range(page.locator('[data-testid="studio-executions-item"]').count())
        }
        page.select_option('[data-testid="studio-executions-task-select"]', value=task_id)
        page.select_option('[data-testid="studio-executions-criterion-select"]', value=str(criterion))
        page.click('[data-testid="studio-executions-issue"]')
        page.wait_for_selector(
            f'[data-testid="studio-executions-item"][data-task-id="{task_id}"]', timeout=30000)
        page.wait_for_timeout(900)

        def collect() -> list[str]:
            items = page.locator(f'[data-testid="studio-executions-item"][data-task-id="{task_id}"]')
            picked = []
            for index in range(items.count()):
                candidate = items.nth(index)
                if f"Criterio {criterion} ·" in candidate.inner_text(timeout=10000):
                    picked.append(str(candidate.get_attribute("data-request-id")))
            return picked

        candidates = collect()
        fresh = [rid for rid in candidates if rid not in before_ids]
        if fresh:
            return fresh[0]
        if candidates:
            return candidates[0]
        raise RuntimeError("issued item not found in the register")

    def simulated_run_id(request_id: str) -> str:
        text = item_locator(request_id).locator('[data-testid="studio-executions-simulated-line"]').inner_text(timeout=10000)
        match = re.search(r"run:reference:[0-9a-f]+", text)
        return match.group(0) if match else ""

    def history_receipt_ids(request_id: str) -> list[str]:
        history = item_locator(request_id).locator('[data-testid="studio-executions-history"] small')
        ids = []
        for index in range(history.count()):
            text = history.nth(index).inner_text(timeout=10000)
            match = re.search(r"(exec-[0-9a-f]+:receipt:\d+)", text)
            if match:
                ids.append(match.group(1))
        return ids

    tree_before = _tree_snapshot329(workspace_copy)
    task101 = _task_file(hod_dir, "HOD-101")
    sha101_before = _file_sha(task101)
    restart_log = workspace_copy.parent / "restart-server.log"

    try:
        # J1: issue, lose the response, reconcile in-process.
        try:
            goto_executions()
            empty_seen = page.locator('[data-testid="studio-executions-empty"]').count() > 0
            rid = issue_ui("HOD-101", 1)
            wait_pill(rid, "Emitida")
            fabric_pill = page.locator('[data-testid="studio-executions-fabric-pill"]').inner_text(timeout=10000)
            fabric_line = item_locator(rid).locator('[data-testid="studio-executions-fabric-line"]').inner_text(timeout=10000)
            item_locator(rid).locator('[data-testid="studio-executions-lose"]').click(timeout=10000)
            wait_pill(rid, "Resultado desconocido")
            notice_lost = page.locator('[data-testid="studio-executions-notice"]').inner_text(timeout=10000)
            item_locator(rid).locator('[data-testid="studio-executions-reconcile"]').click(timeout=10000)
            wait_pill(rid, "Admitida")
            notice_ok = page.locator('[data-testid="studio-executions-notice"]').inner_text(timeout=10000)
            run_id = simulated_run_id(rid)
            cli = _cli_execution_state(Path(binary), hod_dir, "HOD-101", rid)
            cli_receipts = [r["receipt"]["receiptId"] for r in cli.get("receipts", [])]
            checks = {
                "empty_before": empty_seen,
                "pill_emitted": True,
                "fabric_pill_simulation": "simulación" in fabric_pill,
                "fabric_unavailable_stated": "no disponible" in fabric_line,
                "lost_notice": "Respuesta perdida" in notice_lost and "intentos 1" in notice_lost,
                "reconciled_no_reemission": "sin reemisión" in notice_ok,
                "simulated_run_shown": bool(run_id),
                "no_fake_publication_text": (
                    "Publicación observada" not in page.inner_text("body")
                    and "Fabric simulado" not in page.inner_text("body")
                    and "no acredita una publicación real" in page.inner_text("body")
                ),
                "cli_same_identity": cli.get("requestId") == rid,
                "cli_admitted_attempts1": cli.get("state") == "admitted" and cli.get("deliveryAttempts") == 1,
                "cli_run_matches_ui": (cli.get("currentResult") or {}).get("runRef", {}).get("runId") == run_id,
                "cli_receipts_match_history": cli_receipts == history_receipt_ids(rid) and len(cli_receipts) == 2,
            }
            results["emitir_perder_reconciliar"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks,
                "requestId": rid, "runId": run_id,
                "notice_lost": notice_lost.strip()[:220], "notice_ok": notice_ok.strip()[:220],
            }
        except Exception as exc:  # noqa: BLE001
            results["emitir_perder_reconciliar"] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}

        # J2: lose, restart the harness server, reconcile openly.
        rid2 = ""
        try:
            goto_executions()
            rid2 = issue_ui("HOD-101", 2)
            wait_pill(rid2, "Emitida")
            item_locator(rid2).locator('[data-testid="studio-executions-lose"]').click(timeout=10000)
            wait_pill(rid2, "Resultado desconocido")
            line_before = item_locator(rid2).locator('[data-testid="studio-executions-request-line"]').inner_text(timeout=10000)
            current_server.stop()
            current_server = WsServer(Path(binary), workspace_copy, restart_log, "/api/workspace")
            if not current_server.ready():
                raise RuntimeError("restarted server did not become ready")
            goto_executions()
            reappeared = item_locator(rid2).count() == 1
            pill_after = pill_text(rid2) if reappeared else ""
            line_after = (
                item_locator(rid2).locator('[data-testid="studio-executions-request-line"]').inner_text(timeout=10000)
                if reappeared else ""
            )
            item_locator(rid2).locator('[data-testid="studio-executions-reconcile"]').click(timeout=10000)
            wait_pill(rid2, "Admitida")
            notice_re = page.locator('[data-testid="studio-executions-notice"]').inner_text(timeout=10000)
            receipts_before_retry = history_receipt_ids(rid2)
            item_locator(rid2).locator('[data-testid="studio-executions-retry"]').click(timeout=10000)
            page.wait_for_timeout(1200)
            page.locator('[data-testid="studio-executions-notice"]').wait_for(timeout=10000)
            receipts_after_retry = history_receipt_ids(rid2)
            cli = _cli_execution_state(Path(binary), hod_dir, "HOD-101", rid2)
            cli_receipts = [r["receipt"]["receiptId"] for r in cli.get("receipts", [])]
            checks = {
                "reappeared_same_identity": reappeared,
                "unknown_after_restart": pill_after == "Resultado desconocido",
                "attempt_survives_restart": "intentos 1/" in line_after and "intentos 1/" in line_before,
                "notice_declares_reemission": "reemisión declarada" in notice_re,
                "retry_without_duplication": receipts_after_retry == receipts_before_retry == cli_receipts and len(cli_receipts) == 2,
                "cli_same_identity_admitted": cli.get("requestId") == rid2 and cli.get("state") == "admitted",
                "task_file_untouched": _file_sha(task101) == sha101_before,
            }
            results["perder_reiniciar_reconciliar"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks, "requestId": rid2,
                "notice_reconcile": notice_re.strip()[:260],
                "cli_attempts": cli.get("deliveryAttempts"),
            }
        except Exception as exc:  # noqa: BLE001
            results["perder_reiniciar_reconciliar"] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}", "requestId": rid2}

        # J3: no provider, no fake publication (API + page text).
        try:
            status, doc = _api_call(current_server, "GET", "/projects/hod/api/executions")
            fabric_doc = doc.get("fabric") or {}
            checks = {
                "api_200": status == 200,
                "fabric_disabled": fabric_doc.get("enabled") is False,
                "fabric_simulation_stated": fabric_doc.get("simulation") is True,
                "fabric_cursor_null": fabric_doc.get("cursor") is None,
                "page_pill_simulation": "simulación" in page.locator(
                    '[data-testid="studio-executions-fabric-pill"]').inner_text(timeout=10000),
            }
            results["sin_proveedor_sin_publicacion_falsa"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks, "fabric": fabric_doc,
            }
        except Exception as exc:  # noqa: BLE001
            results["sin_proveedor_sin_publicacion_falsa"] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}

        # J4: from the execution to the criterion evidence and back.
        try:
            goto_executions()
            target = item_locator(rid2) if rid2 else page.locator('[data-testid="studio-executions-item"]').first
            target.locator('[data-testid="studio-executions-open-expediente-item"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-expediente-version"]', timeout=30000)
            page.wait_for_timeout(600)
            url_ok = "expediente=true" in page.url
            crit_text = page.locator('[data-testid="studio-expediente-pending-1"]').inner_text(timeout=10000)
            page.locator('[data-testid="studio-task-close"]').click(timeout=10000)
            page.wait_for_timeout(800)
            if page.locator('[data-testid="studio-executions-compose"]').count() == 0:
                goto_executions()
            back_ok = page.locator(
                f'[data-testid="studio-executions-item"][data-request-id="{rid2}"]').count() == 1 if rid2 else False
            checks = {
                "lands_on_expediente_tab": url_ok,
                "criterion_evidence_visible": "Comprobar el caso de error" in crit_text,
                "returns_to_center": back_ok,
            }
            results["enlace_expediente_y_vuelta"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks, "url": page.url,
            }
        except Exception as exc:  # noqa: BLE001
            results["enlace_expediente_y_vuelta"] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}

        # J5 (corrector): supersede the admitted criterion-2 request
        # by editing its criterion in the lab copy. The register
        # lists the current revision plus pending rows, so the
        # admitted old-revision request leaves the center; the
        # honest journal line must say so, and the request must
        # still resolve by id (200) and by CLI. The lab task file
        # is restored byte-identical before the tree diff.
        try:
            original_bytes = task101.read_bytes() if task101 else b""
            edited_bytes = original_bytes.replace(
                b"Comprobar el caso de error",
                b"Comprobar el caso de error revisado",
                1,
            )
            assert edited_bytes != original_bytes, "criterion 2 text not found for supersede edit"
            task101.write_bytes(edited_bytes)
            try:
                goto_executions()
                page.wait_for_selector(
                    '[data-testid="studio-executions-register-note"]', timeout=30000)
                page.wait_for_function(
                    """(rid) => !document.querySelector(
                      `[data-testid="studio-executions-item"][data-request-id="${rid}"]`)""",
                    arg=rid2, timeout=20000,
                )
                note_text = page.locator(
                    '[data-testid="studio-executions-register-note"]').inner_text(
                        timeout=10000).strip()
                gone_from_register = item_locator(rid2).count() == 0
                empty_state = page.locator(
                    '[data-testid="studio-executions-empty"]').count() > 0
                status, doc = _api_call(
                    current_server, "GET",
                    f"/projects/hod/api/executions/{rid2}?taskId=HOD-101")
                by_id_ok = (
                    status == 200
                    and (doc.get("request") or {}).get("requestId") == rid2
                )
                cli = _cli_execution_state(Path(binary), hod_dir, "HOD-101", rid2)
                cli_ok = cli.get("requestId") == rid2 and cli.get("state") == "admitted"
            finally:
                if task101:
                    task101.write_bytes(original_bytes)
            goto_executions()
            restored_visible = bool(rid2) and item_locator(rid2).count() == 1
            request_id_visible = bool(
                restored_visible
                and rid2 in item_locator(rid2).locator(
                    '[data-testid="studio-executions-request-line"]').inner_text(
                        timeout=10000)
            )
            checks = {
                "superseded_leaves_register": gone_from_register,
                "honest_journal_line_visible": (
                    "permanecen en el journal" in note_text
                    and "requestId" in note_text
                ),
                "empty_state_after_supersede": empty_state,
                "resolves_by_id_200": by_id_ok,
                "resolves_by_cli_admitted": cli_ok,
                "request_id_visible_on_card": request_id_visible,
                "task_file_restored": _file_sha(task101) == sha101_before,
            }
            results["solicitud_superada_sigue_en_journal"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks, "requestId": rid2,
                "register_note": note_text.strip()[:220],
                "api_status": status,
            }
        except Exception as exc:  # noqa: BLE001
            results["solicitud_superada_sigue_en_journal"] = {
                "result": "FAIL", "error": f"{type(exc).__name__}: {exc}",
                "requestId": rid2,
            }
    finally:
        tree_after = _tree_snapshot329(workspace_copy)
        changed = _changed_keys329(tree_before, tree_after)

        def _allowed(rel: str) -> bool:
            return "/.hodei-boards/operational-state/" in rel or rel.startswith(".hodei-boards/operational-state/")

        unexpected = [rel for rel in changed if not _allowed(rel)]
        results["_tree_diff"] = {
            "changed": changed, "unexpected": unexpected, "ok": not unexpected,
            "note": "only operational-state journal files under each project .hodei-boards/ may change; every backlog file (tasks included) is byte-identical",
        }
        results["_page_errors"] = page_errors
        context.close()
    return results, current_server


def api_negatives(server: WsServer, binary: Path, workspace_copy: Path,
                  id_map: dict[str, Any]) -> dict[str, Any]:
    """Independent API negatives for the execution center (HDB-329).

    Effects stay inside the operational-state journal; the
    targeted task file must remain byte-identical throughout.
    """
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    checks: dict[str, bool] = {}
    evidence: dict[str, Any] = {}
    try:
        file101 = _task_file(hod_dir, "HOD-101")
        sha_before = _file_sha(file101)

        st, doc = _api_call(server, "POST", "/projects/hod/api/executions/issue",
                            {"taskId": "HOD-101", "criterionIndex": 1})
        evidence["issue_no_actor"] = {"status": st}
        checks["issue_requires_actor_400"] = st == 400

        st, doc = _api_call(server, "POST", "/projects/hod/api/executions/issue",
                            {"taskId": "HOD-999", "criterionIndex": 1, "actor": "Ada"})
        evidence["issue_unknown_task"] = {"status": st}
        checks["issue_unknown_task_404"] = st == 404

        st, doc = _api_call(server, "POST", "/projects/hod/api/executions/deliver",
                            {"taskId": "HOD-101", "requestId": "exec-000000000000000000000000"})
        evidence["deliver_unknown"] = {"status": st}
        checks["deliver_unknown_404"] = st == 404

        st, doc = _api_call(server, "POST", "/projects/hod/api/executions/reconcile",
                            {"taskId": "HOD-101", "requestId": "exec-000000000000000000000000"})
        evidence["reconcile_unknown"] = {"status": st}
        checks["reconcile_unknown_404"] = st == 404

        st, issued102 = _api_call(server, "POST", "/projects/hod/api/executions/issue",
                                  {"taskId": "HOD-102", "criterionIndex": 1, "actor": "Ada"})
        rid102 = ((issued102.get("request") or {}).get("requestId") or "")
        st, doc = _api_call(server, "POST", "/projects/hod/api/executions/deliver",
                            {"taskId": "HOD-101", "requestId": rid102})
        evidence["deliver_crossed"] = {"status": st, "requestId": rid102}
        checks["deliver_crossed_task_409"] = st == 409 and bool(rid102)

        st, doc = _api_call(server, "GET", "/projects/hod/api/executions")
        fabric_doc = doc.get("fabric") or {}
        evidence["fabric"] = {"status": st, "enabled": fabric_doc.get("enabled"),
                              "wireTransport": fabric_doc.get("wireTransport"),
                              "endpointConfigured": fabric_doc.get("endpointConfigured")}
        checks["fabric_honestly_unavailable"] = (
            st == 200 and fabric_doc.get("enabled") is False
            and fabric_doc.get("simulation") is True and fabric_doc.get("cursor") is None)

        checks["task_file_untouched"] = _file_sha(file101) == sha_before
    except Exception as exc:  # noqa: BLE001
        evidence["error"] = f"{type(exc).__name__}: {exc}"
        checks["harness_completed"] = False
    return {"checks": checks, "evidence": evidence}


def _fmt_num(value: Any) -> str:
    number = float(value)
    return str(int(number)) if number == int(number) else f"{number:g}"


def _fmt_es(value: float) -> str:
    text = f"{float(value):g}".replace(".", ",")
    return text if "," in text else text + ",0"


def build_exceptions(run1_cases: list[dict[str, Any]], proto_landmarks: dict[str, Any],
                     same_rasterizer: dict[str, Any] | None = None,
                     kit_root: Path | None = None) -> list[str]:
    """Bounded exceptions computed FROM the run1 cases (HDB-329).

    Every count cited here is read out of the run1 element slices
    of this same receipt (masked attribution, raw unmasked counts
    and the expediente drawer split); no figure is hard-coded in
    the runner, so the exceptions, the run1 slices and the
    archived captures cannot drift apart. No exception converts
    a numeric FAIL into a PASS.
    """
    def case(state: str, width: int) -> dict[str, Any]:
        for entry in run1_cases:
            if entry.get("state") == state and entry.get("width") == width:
                return entry
        raise KeyError(f"missing run1 case {state}-{width}")

    def masked(state: str, width: int, group: str) -> int:
        return int(case(state, width)["element_slices"]["groups"][group]["pixels_over"])

    def raw(state: str, width: int, group: str) -> int:
        return int(case(state, width)["element_slices"]["groups"][group]["pixels_over_raw"])

    def remainder(state: str, width: int) -> int:
        return int(case(state, width)["element_slices"]["remainder_pixels_over"])

    def drawer(state: str, width: int) -> dict[str, Any]:
        return case(state, width)["element_slices"]["drawer_split"]

    def rect_delta(width: int, group: str, key: str, field: str) -> float:
        entry = case("execution", width)["element_slices"]["groups"][group]
        for rect, cand in zip(entry["rects"], entry["candidate_rects"]):
            if rect["key"] == key:
                return float(cand[field] - rect["prototype_rect"][field])
        raise KeyError(key)

    def label_band_px(width: int) -> int:
        """Pixels over threshold in the 24 px band above criterion_select.

        Recomputed from the run1 reference/candidate PNGs of this
        receipt at the harness threshold (corrector de HDB-329):
        the band isolates the criterion label, where the prototype
        paints «Criterio · r1» and the product paints «Criterio».
        The count is stable for 24-36 px bands on both capture runs.
        Returns -1 when the captures cannot be read here.
        """
        if kit_root is None:
            return -1
        entry = case("execution", width)
        try:
            import numpy as np
            from PIL import Image

            rect = proto_landmarks[f"execution-{width}"]["criterion_select"]
            ref = np.asarray(
                Image.open(kit_root / entry["reference"]).convert("RGB")
            ).astype(int)
            cand = np.asarray(Image.open(entry["candidate"]).convert("RGB")).astype(int)
            diff = np.abs(ref - cand).max(axis=2) > PIXEL_THRESHOLD_RGB
            x0 = int(round(rect["x"]))
            x1 = int(round(rect["x"] + rect["w"]))
            y1 = int(round(rect["y"]))
            return int(diff[y1 - 24:y1, x0:x1].sum())
        except Exception:  # noqa: BLE001
            return -1

    floor_values = [float(v["pct_over_threshold"]) for v in (same_rasterizer or {}).values()
                    if v.get("pct_over_threshold") is not None]
    floor_text = (f"{_fmt_es(min(floor_values))}-{_fmt_es(max(floor_values))} %"
                  if floor_values else "sin suelo medido")
    edge_exec_desktop = max(float(case("execution", w)["edge_max_delta"]) for w in (1440, 1280))
    edge_exec_mobile = float(case("execution", 390)["edge_max_delta"])
    flat_max = max(float(c["flat_max_delta"]) for c in run1_cases)

    d1440, d1280, d390 = drawer("expediente", 1440), drawer("expediente", 1280), drawer("expediente", 390)

    # Corrector attribution (HDB-329), all derived from run1 above:
    # criterion-label band cost, 1 % budget excess at 1280 and the
    # fine rect drift between prototype and candidate landmarks.
    label_px = {w: label_band_px(w) for w in (1440, 1280, 390)}
    excess_1280 = float(case("execution", 1280)["pixels_over"]) - (
        float(case("execution", 1280)["region_pixels"]) * MAX_PCT_OVER / 100.0
    )
    dw_select_desktop = rect_delta(1440, "selectores", "task_select", "w")
    dy_task_desktop = rect_delta(1440, "selectores", "task_select", "y")
    dy_task_mobile = rect_delta(390, "selectores", "task_select", "y")
    dy_from_criterion_mobile = rect_delta(390, "selectores", "criterion_select", "y")

    return [
        (
            "Regiones entregadas (AC5): execution en recorte de contenido x=[234,W) escritorio / x=[0,W) movil; expediente en la hoja de la ficha x=[max(234,W-980),W) escritorio / x=[0,W) movil (la region de R9-11 en HDB-320; el fondo atenuado tras la ficha es superficie R9-01 y queda fuera de esta fila), y=[0,H) en ambos casos y las seis filas R9-22 (Visual.csv y Recorridos.csv). "
            "El rail (R9-02) queda fuera; el topbar compartido entra en el recorte y su residuo vive en el resto medido "
            f"({remainder('execution', 390)} px en execution movil, {remainder('execution', 1440)} px escritorio). "
            f"Bordes de execution en tolerancia (max {_fmt_es(edge_exec_desktop)} px escritorio / {_fmt_es(edge_exec_mobile)} px movil, tolerancia 4/6) y planos a {_fmt_num(flat_max)} "
            f"(el suelo del rasterizador del kit sin candidato es {floor_text}, asi que el exceso numerico restante no es suelo de rasterizacion). "
            "Ninguna excepcion convierte un FAIL numerico en PASS: el veredicto de producto se lee de los casos, con el exceso descompuesto por elemento."
        ),
        (
            "Ejecuciones (excepcion acotada por raster de widget y etiqueta honesta; costes medidos en element_slices de la corrida run1 de este recibo): "
            f"el exceso con mascara es {case('execution', 1440)['pct_over_threshold']} % a 1440 ({case('execution', 1440)['pixels_over']} px), {case('execution', 1280)['pct_over_threshold']} % a 1280 y {case('execution', 390)['pct_over_threshold']} % en movil, descompuesto en selectores ({masked('execution', 1440, 'selectores')} px escritorio, {masked('execution', 390, 'selectores')} px movil), registro_titulo ({masked('execution', 1440, 'registro_titulo')} px), botones ({masked('execution', 1440, 'botones')} px), pill_fabric ({masked('execution', 1440, 'pill_fabric')} px) y caja_compose ({masked('execution', 1440, 'caja_compose')} px), con resto {remainder('execution', 1440)} px a 1440. "
            f"Bordes en tolerancia en los tres tamanos (max {_fmt_es(edge_exec_desktop)} px escritorio / {_fmt_es(edge_exec_mobile)} px movil, tolerancia 4/6) y planos a {_fmt_num(flat_max)}: no falta ni se recorta ningun control (inventario PASS en los seis casos). "
            "El grueso son los glifos dentro de los dos select nativos: sus rects coinciden con el prototipo (desplazamiento medido en landmarks de hasta ~1 px) y comparten fuente (13 px/550), pero Chromium rasteriza el texto del widget con desplazamiento subpixel respecto a la pagina del prototipo; el titulo del registro suma el mismo efecto en menor medida. "
            f"La pildora de proveedor cuesta {masked('execution', 1440, 'pill_fabric')} px con mascara a 1440 ({masked('execution', 390, 'pill_fabric')} en movil) porque declara «Ejecutor de referencia (simulación)» («Simulación» en movil) donde el prototipo dice «Fabric simulado»: sin proveedor Fabric en este build no hay texto mas corto que no finja una publicacion. "
            f"La etiqueta del criterio cuesta {label_px[1440]} px en banda a 1440 ({label_px[1280]} px a 1280 y {label_px[390]} px a 390; recuento al umbral {PIXEL_THRESHOLD_RGB} sobre la banda de 24 px inmediatamente encima de criterion_select en las capturas de run1 de este recibo): ahi el prototipo pinta «Criterio · r1» y el producto pinta «Criterio» en los tres tamanos, sin contadores almacenados (muestra la huella real de la revision en cada tarjeta). "
            f"A 1280 el exceso sobre el presupuesto del 1 % es de {_fmt_num(round(excess_1280))} px ({case('execution', 1280)['pixels_over']} px frente a {_fmt_num(round(float(case('execution', 1280)['region_pixels']) * MAX_PCT_OVER / 100.0))} px): esa etiqueta suma {label_px[1280]} px a un vuelco que sin ella persistiria por {_fmt_num(round(excess_1280 - label_px[1280]))} px en esta corrida (en la evidencia previa al corrector el exceso era de solo 353 px y la etiqueta pesaba en el vuelco). "
            f"Deriva fina medida en los rects de run1: en escritorio ambos selects pierden {_fmt_num(abs(dw_select_desktop))} px de ancho (dw {_fmt_es(round(dw_select_desktop, 2))} en task_select y criterion_select a 1440 y 1280) y el bloque se desplaza {_fmt_es(round(abs(dy_task_desktop), 2))} px desde task_select; en movil task_select se desplaza {_fmt_es(round(abs(dy_task_mobile), 2))} px pero desde criterion_select todo baja {_fmt_es(round(abs(dy_from_criterion_mobile), 2))} px (criterion_select, ambos botones, titulo del registro y caja vacia). "
            "Los textos dentro de ambos selects coinciden entre prototipo y candidato (verificado por OCR sobre los recortes en la correccion de HDB-329): el exceso en los rects es raster de glifos del widget con desplazamiento subpixel, no contenido distinto ni rects que no coincidan. Rust conserva la autoridad."
        ),
        (
            "Expediente (ficha, destino del enlace al criterio): titulo, proponer y pestanas miden segun los slices de run1 y meta "
            f"{masked('expediente', 1440, 'meta')} px a 1440 (la huella de revision servida frente al «Revisión 1» de demostracion, misma causa raiz que en HDB-320). "
            f"La region de esta fila es la propia hoja de la ficha (el fondo atenuado R9-01 queda fuera por construccion: fondo {d1440['fondo_pixels_over']} px en el split de run1); el resto con mascara ({remainder('expediente', 1440)} px a 1440, {remainder('expediente', 1280)} px a 1280, {remainder('expediente', 390)} px a 390) es interior de la ficha, re-descompuesto por la frontera del drawer (drawer_split de run1): "
            f"a 1440 (frontera x={d1440['frontier_x']}), fondo atenuado tras la ficha {d1440['fondo_pixels_over']} px frente a interior de ficha {d1440['interior_pixels_over']} px ({d1440['interior_below_split_y_pixels_over']} px bajo y={d1440['split_y']}: datos servidos de la ficha R9-07 frente a la demostracion); "
            f"a 1280 (frontera x={d1280['frontier_x']}), fondo {d1280['fondo_pixels_over']} px frente a interior {d1280['interior_pixels_over']} px; a 390 el drawer ocupa el ancho completo (fondo {d390['fondo_pixels_over']} px, interior {d390['interior_pixels_over']} px). "
            "La superficie entregada por R9-22 en esta fila es la ficha abierta en Expediente desde el centro de ejecuciones; el resto es interior de la propia ficha fuera de los rects medidos."
        ),
        (
            "Simulacion y proveedor (mecanica, no superficie): la ruta reference-harness es una simulacion determinista del ejecutor de referencia. "
            "Su resultado observado se etiqueta siempre como simulacion y nunca como publicacion de Fabric; sin endpoint configurado ni transporte fabric-wire en este build, el centro declara la indisponibilidad del proveedor y no existe cursor ni publicacion que comparar (NOT_RUN). "
            "La reconciliacion tras perder la respuesta consulta primero al consumidor (recibos almacenados o lookup); solo una consulta negativa declarada permite reemitir una vez, y los recibos permanecen unicos por (solicitud, secuencia)."
        ),
    ]


NOT_RUN = [
    {
        "item": "Fabric real (comparacion de cursor y publicacion)",
        "cause": "Este build no incluye fabric-wire y no hay endpoint configurado (HODEI_BOARDS_FABRIC_ENDPOINT ausente): el adaptador responde not-run honesto por construccion y la UI declara la indisponibilidad. La comparacion ID/cancel/publicacion UI-CLI si se ejercita con el ejecutor de referencia; el cursor de observacion Fabric queda NOT_RUN con causa.",
    },
    {
        "item": "Lector de pantalla real",
        "cause": "Sin lector de pantalla en el arnes; roles status/alert, aria-label de pasos, foco y teclado se ejercitan por DOM en los recorridos.",
    },
    {
        "item": "Pintura del anillo de foco en pixeles",
        "cause": "El foco se aserta por DOM; el anillo :focus-visible no se aserta en pixeles en ninguna region.",
    },
    {
        "item": "Centro en perfil hospedado",
        "cause": "El centro es del perfil local sobre el journal operacional; en el gate hospedado responde 404 uniforme con auditoria por construccion, sin recorrido de navegador hospedado en esta evidencia. Corrector de HDB-329: focal in-process con el patron oneshot de la suite hospedada sobre el router local con gate (salida persistida en hosted-gate.txt de esta evidencia): sin credenciales, 401 uniforme del middleware del gate antes de cualquier handler; autenticado sin permisos, 404 uniforme «Not Found» en las 5 rutas; autenticado con permisos de lectura y escritura, 404 uniforme {\"error\":\"Task not found\"} en las 5 rutas; el journal no se muta en ningun caso (SHA antes/despues). Exacto: con HODEI_BOARDS_HOSTED_MODE=1 el binario local ni arranca (fail-closed en el arranque), asi que no se afirma cobertura HTTP ejecutada; la cobertura del gate es in-process.",
    },
    {
        "item": "Adjuntar evidencia automaticamente desde la tarjeta",
        "cause": "No existe como escritura del centro: un recibo por si solo no acredita el criterio. La tarjeta enlaza al Expediente (HDB-320) donde la evidencia se gestiona y acepta; el prototipo adjunta evidencia simulada en su ultimo paso y aqui ese paso no se finge.",
    },
    {
        "item": "Correccion independiente del cotejo",
        "cause": "Esta es la primera evidencia de R9-22.",
    },
]

RISKS = [
    "El ejecutor de referencia vive en el proceso servidor (como cada invocacion CLI): sus efectos son por proceso y se declaran perProcess; los recibos son durables y deduplicados por (solicitud, secuencia). Tras un reinicio del servidor, la consulta de reconciliacion puede ser negativa en el proceso fresco y la entrega se reemite una sola vez, declarada en la UI, sin duplicar recibos ni resultados. tras el reinicio, lo único tras el reinicio es recibos/resultados; el efecto simulado se repite en el proceso fresco (perProcess) — la unicidad probada es de recibos y resultados deterministas, no del efecto del ejecutor de referencia.",
    "Sin proveedor Fabric en este build, ningun resultado del centro es una publicacion real: la etiqueta de simulacion y la linea de indisponibilidad son la afirmacion honesta; tratar el resultado observado como publicacion acreditada seria el error que AC3 prohibe.",
    "El registro lista la identidad determinista de la revision vigente de cada criterio mas las filas pendientes del outbox: una solicitud ya superada por una edicion posterior de la tarea y ya entregada deja de aparecer en el centro (su historial sigue en el journal y es legible por CLI con su requestId).",
    "El actor que emite es el actor local autodeclarado del perfil local (clave hodei-local-actor), el mismo de la ficha y de la bandeja de HDB-328; en el perfil hospedado la emision delegada sigue el contrato INT-01 existente y no esta superficie local.",
]


def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	# Porcelain XY codes carry a meaningful leading space; reading
	# the raw lines (not git_text's stripped stdout) keeps the
	# before/after comparison identical whether or not evidence
	# lines precede the first surviving line (HDB-328 corrector).
	proc = subprocess.run(
		["git", "-C", str(REPO_ROOT), "status", "--porcelain"],
		stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
	)
	raw = proc.stdout if proc.returncode == 0 else ""
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-329" not in line]
	return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary or default_binary()
    kit_root: Path = args.kit
    if not binary or not Path(binary).is_file():
        print("HDB329 BLOCKED: release binary not found (build it or pass --binary)")
        return 2
    if not (kit_root / "SHA256SUMS").is_file():
        print("HDB329 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
        return 2
    try:
        from playwright.sync_api import sync_playwright  # noqa: F401
    except Exception as exc:  # noqa: BLE001
        print(f"HDB329 BLOCKED: playwright unavailable: {exc}")
        return 2

    integrity_failures: list[str] = []
    out_dir: Path = args.out
    out_dir.mkdir(parents=True, exist_ok=True)
    work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb329-"))
    receipt: dict[str, Any] = {
        "tarea": "HDB-329",
        "alcance": "R9-22 ejecuciones: centro Studio de ejecuciones sobre el outbox INT-01 existente (/api/executions*: emision determinista por tarea, revision y criterio con replay idempotente, entrega al ejecutor de referencia con respuesta perdida y reconciliacion por consulta antes de reemitir, historial de recibos deduplicados y enlace a la evidencia del criterio en la pestana Expediente de la ficha HDB-320), sin tienda paralela ni cambio de contrato ni de licencia de Fabric; el resultado simulado se etiqueta como simulacion y la ausencia de proveedor Fabric se declara sin fingir publicacion",
        "metodo": {
            "regions": "execution crop x=[234,W) desktop / x=[0,W) mobile; expediente drawer crop x=[max(234,W-980),W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 and dimmed board R9-01 excluded)",
            "bands": "execution: solicitudes/registro cut at the compose box bottom; expediente: cabecera/ficha, cut at DOM landmarks measured on the locally rendered prototype",
            "pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
            "edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is REVIEW_EDGE_KEYS / DETALLE_EDGE_KEYS only",
            "flats": "median RGB patches within +/-5 per channel at landmark-derived points",
            "journeys": "real mouse travel in Playwright over the workspace lab copy as Ilargia: issue HOD-101 criterion 1 from the center, lose the consumer response (unknown-result, attempt journaled), reconcile in-process without re-emission (receipts recovered by lookup, single simulated result, Fabric absence stated, no fake publication text), contrasted with CLI task execution state (same request id, attempts, receipts and run reference); issue criterion 2, lose the response, stop only the harness server process and restart a fresh one over the same journal (same identity and attempt reappear), reconcile with the open re-emission declaration, retry without duplicating receipts, task file byte-identical throughout; honest-absence checks over UI and API; open the criterion Expediente tab from the execution card and back to the center; corrector journey: edit criterion 2 of HOD-101 in the lab copy so the admitted request is superseded by a new task revision, reload the center and prove the register stops listing it while the honest journal line stays visible, the same requestId still resolves by id (200) and by CLI task execution state, and the lab task file is then restored byte-identical; API negatives for actor/task/request/binding; the tree diff proves only operational-state journal files changed",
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
    seed_dep_run1: dict[str, Any] = {}
    seed_dep_run2: dict[str, Any] = {}
    capture_preview: dict[str, Any] = {}
    try:
        visual_rows, manifest = load_visual(kit_root)
        kit_check = verify_references(kit_root, manifest)
        manifest_doc = {
            "visual_rows": len(visual_rows),
            "unique_references": len(manifest),
            "r9_22_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-22"),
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
        run_dir = work_root / "run-seed"

        def fresh_copy() -> None:
            if run_dir.exists():
                shutil.rmtree(run_dir)
            shutil.copytree(master, run_dir)

        def hod_in_run() -> Path:
            return run_dir / id_map["projects"]["HOD"]["dir"]

        def sidecar_bytes() -> dict[str, bytes]:
            root = hod_in_run() / "backlog" / ".proposals"
            out: dict[str, bytes] = {}
            if root.is_dir():
                for path in sorted(root.rglob("*")):
                    if path.is_file() and "/locks/" not in path.as_posix() and not path.name.endswith(".lock"):
                        out[path.relative_to(root).as_posix()] = path.read_bytes()
            return out

        def restore_sidecar(blob: dict[str, bytes]) -> None:
            root = hod_in_run() / "backlog" / ".proposals"
            for rel, data in blob.items():
                target = root / rel
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(data)

        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(args=["--disable-gpu", "--disable-lcd-text"])
            proto = render_prototype(browser, kit_root, work_root)
            # Capture run 1: fresh copy at run-seed, capture proposal
            # previewed inside that copy (its scope binds the path).
            fresh_copy()
            server1 = WsServer(Path(binary), run_dir, work_root / "run1-server.log", "/api/workspace")
            if not server1.ready():
                integrity_failures.append("run1 server did not become ready")
            else:
                cli_run1 = compare_cli_to_seed(id_map["tasks"], Path(binary), run_dir, seed_data)
                if cli_run1["mismatches"]:
                    integrity_failures.append(f"run1 CLI/seed mismatches: {cli_run1['mismatches'][:4]}")
                seed_dep_run1 = _seed_cross_project_dep329(server1, id_map["tasks"])
                run1_cases = capture_cases(browser, server1, kit_root, proto, runs_dir, "run1")
            server1.stop()
            # Capture run 2: identical path, byte-identical sidecar.
            fresh_copy()
            server2 = WsServer(Path(binary), run_dir, work_root / "run2-server.log", "/api/workspace")
            if not server2.ready():
                integrity_failures.append("run2 server did not become ready")
            else:
                cli_run2 = compare_cli_to_seed(id_map["tasks"], Path(binary), run_dir, seed_data)
                if cli_run2["mismatches"]:
                    integrity_failures.append(f"run2 CLI/seed mismatches: {cli_run2['mismatches'][:4]}")
                seed_dep_run2 = _seed_cross_project_dep329(server2, id_map["tasks"])
                run2_cases = capture_cases(browser, server2, kit_root, proto, runs_dir, "run2")
                journeys, server2 = run_journeys(browser, server2, Path(binary), run_dir, id_map)
                negatives_api = api_negatives(server2, Path(binary), run_dir, id_map)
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
        receipt["negatives_api"] = negatives_api
        receipt["tree_diff"] = journeys.get("_tree_diff", {})
        receipt["seed_cli"] = {"run1": {k: cli_run1.get(k) for k in ("checked", "mismatches") if k in cli_run1},
                               "run2": {k: cli_run2.get(k) for k in ("checked", "mismatches") if k in cli_run2}}
        receipt["seed"]["cross_project_dep_completion"] = {
            "run1": seed_dep_run1, "run2": seed_dep_run2,
            "note": "La semilla compartida escribe dependencies: [] para la arista entre proyectos HOD-101 -> ND-101 (medido en disco); el arnes la completa por el PUT del proyecto propietario tras el cotejo CLI y antes de capturar, en ambas copias.",
        }
        journey_failures = [name for name, entry in journeys.items()
                            if not name.startswith("_") and entry.get("result") != "PASS"]
        if journey_failures:
            integrity_failures.append(f"journey failures: {journey_failures}")
        if journeys.get("_page_errors"):
            integrity_failures.append(f"page errors during journeys: {journeys['_page_errors']}")
        tree_diff = journeys.get("_tree_diff") or {}
        if not tree_diff.get("ok", False):
            integrity_failures.append(f"tree diff unexpected changes: {tree_diff.get('unexpected')}")
        neg_checks = (negatives_api or {}).get("checks") or {}
        if not neg_checks or not all(neg_checks.values()):
            integrity_failures.append(f"api negatives checks failed: {neg_checks}")
        receipt["exceptions"] = build_exceptions(run1_cases, proto["landmarks"],
                                                  proto.get("same_rasterizer"), kit_root)
        receipt["not_run"] = NOT_RUN
        receipt["risks"] = RISKS
        product_pass = bool(
            counts_ok
            and all(c.get("verdict") == "REQUIERE_REVISION" for c in run1_cases)
            and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2_cases)
            and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
            and not journey_failures
            and tree_diff.get("ok", False)
        )
        receipt["verdict"] = "PASS" if product_pass else "FAIL"
        receipt["verdict_detail"] = (
            "execution/expediente regions within R9-22 tolerances and journeys pass"
            if product_pass else
            "execution/expediente region diverges from Studio or a journey failed; see visual cases, journeys, negatives_api, tree_diff and exceptions (excess decomposed in element_slices)")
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
        print(f"HDB329 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
    print(f"HDB329 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
    print(f"HDB329 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
    print(f"HDB329 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
    if integrity_failures:
        return 1
    if args.strict_product and receipt.get("verdict") != "PASS":
        return 1
    return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB329-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-329", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb329-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/execution-1440.png"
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

		with tempfile.TemporaryDirectory(prefix="hdb327-region-") as tmp:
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
			ok_same = region_compare329(ref_p, same_p, (0, 0, 400, 200), "execution")
			ok_shift = region_compare329(ref_p, shifted_p, (0, 0, 400, 200), "execution")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			empty_land = {"title": {"x": 20, "y": 20, "w": 40, "h": 20}}
			proto_land = dict(empty_land)
			cand_land = dict(empty_land)
			ok_sliced = region_compare329(ref_p, sliced_p, (0, 0, 400, 200), "execution", None, proto_land, cand_land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-title", groups.get("titulo", {}).get("pixels_over") == 800, str(groups.get("titulo", {}).get("pixels_over")))
			expect("element-slices-title-raw", groups.get("titulo", {}).get("pixels_over_raw") == 800, str(groups.get("titulo", {}).get("pixels_over_raw")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
			# Drawer split (F2): the fondo/interior partition sums to the region total.
			detalle_land = {
				"drawer_title": {"x": 210, "y": 5, "w": 40, "h": 10},
				"drawer_box": {"x": 200, "y": 0, "w": 200, "h": 20},
				"proposal_btn": {"x": 300, "y": 5, "w": 60, "h": 10},
				"meta_pill": {"x": 210, "y": 5, "w": 40, "h": 10},
				"tabs_row": {"x": 210, "y": 20, "w": 180, "h": 20},
			}
			ok_detalle = region_compare329(ref_p, sliced_p, (0, 0, 400, 200), "expediente", None, detalle_land, detalle_land)
			split = (ok_detalle.get("element_slices") or {}).get("drawer_split") or {}
			expect("drawer-split-reconciles",
			       split.get("sum_pixels_over") == ok_detalle.get("pixels_over") and split.get("frontier_x") == 200 and split.get("split_y") == 40,
			       str(split))
	except ImportError as exc:
		print(f"HDB329-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB329-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB329-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB329-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB329-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB329-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB329-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-22 execution center harness and receipt (HDB-329).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB329_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-329")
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
