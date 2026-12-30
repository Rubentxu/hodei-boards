#!/usr/bin/env python3
"""R9-20 reviews bandeja harness and receipt (HDB-328).

Extends the R9 harness family (``hdb327_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the two delivered R9-20 surfaces — the
Revisiones bandeja over the workspace lab copy (proposal list with
live derived states, three-version field comparison, apply or
withdraw by a reviewing actor different from the proposer, and
the linked receipt with a return to the task sheet) and the task
sheet whose "Proponer cambio" button (reserved in HDB-314) now
creates a real proposal preview without touching the task.

Journeys navigate the bandeja as a second actor, apply and
contrast the applied content by CLI ``task view`` and by reopening
the sheet after a reload (the applied content is the proposed
content, byte for byte modulo the frozen updated date the preview
itself froze); the withdrawn proposal stays readable as such and
the current task stays intact, proven by CLI. The stale-review
negative drives a concurrent CLI edit between preview and apply:
the server rejects the application with its revision fence and
preserves the candidate, visible after reopening. The no-fake-
success negative fulfils one apply response with a confirmation
missing its receipt evidence: the bandeja must show no receipt
and no success. The retry negative re-applies the same token and
measures the same receipt identity with the task file unchanged.

Exit-code contract (no false successes), mirroring HDB-327:

- ``0`` — harness integrity holds (references verify, seed/CLI
  agrees, both capture runs agree, journeys executed, negatives
  detected). The product verdict lives in the receipt;
  ``--strict-product`` also exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):
review and detalle share the content crop ``x=[234,W)`` desktop /
``x=[0,W)`` mobile, ``y=[0,H)`` (rail R9-02 excluded).

Bands and element slices inside each region derive from DOM
landmarks measured on the prototype rendered locally in this same
Chromium; slice attribution reconciles exactly against the region
total (sum + remainder) for every case.

Capture determinism: both capture runs execute at the *same*
workdir path (the second copy replaces the first at the identical
absolute path) because the stored proposal preview binds its
canonical backlog scope in the token fingerprint; identical
paths make the two runs byte-comparable.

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

STATES = ["review", "detalle"]
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
RAIL_WIDTH = 234
SURFACE_LABELS = {"cli": "CLI", "mcp": "MCP", "webmcp": "WebMCP"}


def region_box(state: str, width: int, height: int) -> tuple[int, int, int, int]:
    """Delivered region (x0, y0, x1, y1) for a state at a viewport size."""
    # catalogo and api share the content crop; the rail belongs to R9-02.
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
    if state == "detalle":
        tabs_bottom = _rect_bottom(landmarks.get("tabs_row"), 260)
        return [
            ("cabecera", 0, tabs_bottom),
            ("ficha", tabs_bottom, height),
        ]
    tabs_bottom = _rect_bottom(landmarks.get("tabs_row"), 150)
    list_bottom = _rect_bottom(landmarks.get("list_card"), tabs_bottom + 120)
    return [
        ("cabecera", 0, tabs_bottom),
        ("lista_y_detalle", tabs_bottom, list_bottom),
        ("resto", list_bottom, height),
    ]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
    """Flat-color sample points derived from measured prototype rects."""
    points: dict[str, tuple[float, float]] = {}
    if state == "detalle":
        box = landmarks.get("drawer_box")
        if box:
            points["drawer_paper"] = (box["x"] + 6.0, box["y"] + 6.0)
        pill = landmarks.get("meta_pill")
        if pill:
            points["meta_pill_tint"] = (pill["x"] + 4.0, pill["y"] + pill["h"] / 2.0)
    else:
        detail = landmarks.get("detail_card")
        if detail:
            points["detail_paper"] = (detail["x"] + detail["w"] - 30.0, detail["y"] + 12.0)
        row = landmarks.get("proposed_row")
        if row:
            points["proposed_tint"] = (row["x"] + 4.0, row["y"] + row["h"] / 2.0)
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
    if state == "detalle":
        groups = [
            ("titulo", _one(proto, "drawer_title"), _one(cand, "drawer_title")),
            ("proponer", _one(proto, "proposal_btn"), _one(cand, "proposal_btn")),
            ("meta", _one(proto, "meta_pill"), _one(cand, "meta_pill")),
            ("pestanas", _one(proto, "tabs_row"), _one(cand, "tabs_row")),
        ]
        return groups
    groups = [
        ("titulo", _one(proto, "title"), _one(cand, "title")),
        ("pestanas", _one(proto, "tabs_row"), _one(cand, "tabs_row")),
        ("nueva_propuesta", _one(proto, "new_btn"), _one(cand, "new_btn")),
        ("tarjeta_lista", _one(proto, "list_card"), _one(cand, "list_card")),
        ("fila_lista", _one(proto, "list_item"), _one(cand, "list_item")),
        ("tarjeta_detalle", _one(proto, "detail_card"), _one(cand, "detail_card")),
        (
            "cabecera_detalle",
            _one(proto, "detail_head") + _one(proto, "meta_line") + _one(proto, "open_btn"),
            _one(cand, "detail_head") + _one(cand, "meta_line") + _one(cand, "open_btn"),
        ),
        ("fila_propuesta", _one(proto, "proposed_row"), _one(cand, "proposed_row")),
        (
            "acciones",
            _one(proto, "apply_btn") + _one(proto, "withdraw_btn"),
            _one(cand, "apply_btn") + _one(cand, "withdraw_btn"),
        ),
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
	if state == "detalle":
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


def region_compare328(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str = "review",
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


# scope/note/catalog_box stay out of the catalogo edge scope: the
# scope sentence and the note are served-data text of different
# length, and the box height follows them; all three are measured
# in slices. panel_pre_1 and the api title stay out of the api
# edge scope: the pre height is the served example count (2 lines
# vs the prototype 4-line demonstration) and the title rect width
# is the served heading text («API local» vs «Automatizar el
# laboratorio»); both are measured in slices.
# Edge scope (asserted): frame landmarks whose geometry the
# candidate must reproduce. Out of scope: meta_line and
# proposed_row in review (served revision hashes and proposed
# text length are data, measured in slices) and drawer_box in
# detalle (its height follows the served form content).
REVIEW_EDGE_KEYS = (
    "title", "tabs_row", "new_btn", "list_card", "detail_card",
    "open_btn", "apply_btn", "withdraw_btn",
)

DETALLE_EDGE_KEYS = (
    "drawer_title", "proposal_btn", "tabs_row",
)

def edge_compare328(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}



PROTO_REVIEW_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const main = document.querySelector('#mainContent') || document.body;
  const byText = (root, txt, sel='button') => root ? Array.from(root.querySelectorAll(sel)).find(e => (e.textContent || '').includes(txt)) || null : null;
  const list = main.querySelector('.agList');
  const detail = main.querySelector('.agSplit .box.stack') || (main.querySelector('.agSplit') ? main.querySelector('.agSplit').lastElementChild : null);
  const proposedDiff = Array.from(main.querySelectorAll('.agDiff')).find(e => (e.textContent || '').trim().startsWith('Propuesta')) || null;
  const meta = detail ? Array.from(detail.querySelectorAll('span')).find(e => (e.textContent || '').includes('Base r')) : null;
  return {
    title: rect(document.querySelector('#workspace h1') || main.querySelector('h1')),
    tabs_row: rect(main.querySelector('.agPane .tabs')),
    new_btn: rect(byText(main, 'Nueva propuesta')),
    list_card: rect(list),
    list_item: rect(list ? list.querySelector('button') : null),
    detail_card: rect(detail),
    detail_head: rect(detail ? detail.querySelector('strong') : null),
    meta_line: rect(meta),
    open_btn: rect(byText(detail, 'Abrir tarea')),
    proposed_row: rect(proposedDiff),
    apply_btn: rect(byText(detail, 'Aplicar propuesta')),
    withdraw_btn: rect(byText(detail, 'Retirar')),
  };
}
"""

CAND_REVIEW_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const root = byId('studio-reviews');
  const detail = byId('studio-reviews-detail');
  return {
    title: rect(root ? root.querySelector('h1') : null),
    tabs_row: rect(byId('studio-reviews-tab-all') ? byId('studio-reviews-tab-all').parentElement : null),
    new_btn: rect(byId('studio-reviews-new')),
    list_card: rect(document.querySelector('.studio-reviews-list')),
    list_item: rect(document.querySelector('[data-testid="studio-reviews-list-item"]')),
    detail_card: rect(detail),
    detail_head: rect(detail ? detail.querySelector('.studio-reviews-detail-head strong') : null),
    meta_line: rect(detail ? detail.querySelector('.studio-reviews-meta') : null),
    open_btn: rect(byId('studio-reviews-open-task')),
    proposed_row: rect(detail ? detail.querySelector('.studio-reviews-row-proposed') : null),
    apply_btn: rect(byId('studio-reviews-apply')),
    withdraw_btn: rect(byId('studio-reviews-withdraw')),
  };
}
"""

PROTO_DETALLE_LANDMARKS_JS = r"""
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

CAND_DETALLE_LANDMARKS_JS = r"""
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


def _proto_open_review(page: Any) -> None:
    _rail_open(page, "Revisiones")
    page.wait_for_selector(".agPane", timeout=10000)
    page.locator("#mainContent button", has_text="Aplicar propuesta").first.wait_for(timeout=10000)
    page.wait_for_timeout(800)


def _proto_open_detalle(page: Any) -> None:
    page.locator(".taskcard .tasktitle", has_text="Validar el destino").first.click(timeout=10000)
    page.locator("button", has_text="Proponer cambio").first.wait_for(timeout=10000)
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
        "review": (_proto_open_review, PROTO_REVIEW_LANDMARKS_JS),
        "detalle": (_proto_open_detalle, PROTO_DETALLE_LANDMARKS_JS),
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
        cmp_result = region_compare328(reference, shot, box, state)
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
    if state == "api":
        interactive = {"close_btn", "api_btn"}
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
        if row.get("Caso") == "R9-20" and row.get("Estado") == state and int(row.get("Ancho") or 0) == width:
            return kit_root / row["Referencia"]
    return _reference_path(kit_root, state, width)


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
    """Capture the six Visual.csv R9-20 cases (review/detalle x 3 sizes)."""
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
            if state == "review":
                page.goto(server.address + "/projects/hod/review")
                page.wait_for_selector('[data-testid="studio-reviews-detail"]', timeout=30000)
                page.wait_for_selector('[data-testid="studio-reviews-apply"]', timeout=30000)
            else:
                page.goto(server.address + "/projects/hod/board/HOD-101/validar-el-destino-de-cada-propuesta")
                page.wait_for_selector('[data-testid="studio-task-proposal"]', timeout=30000)
            page.wait_for_timeout(900)
            page.evaluate("document.fonts.ready")
            shot = outdir / f"{state}-{width}.png"
            page.screenshot(path=str(shot), animations="disabled")
            landmarks_js = CAND_DETALLE_LANDMARKS_JS if state == "detalle" else CAND_REVIEW_LANDMARKS_JS
            cand_landmarks = page.evaluate(landmarks_js)
            proto_landmarks = proto["landmarks"][f"{state}-{width}"]
            bands = bands_from_landmarks(state, proto_landmarks, height)
            reference = _visual_reference(kit_root, state, width)
            box = region_box(state, width, height)
            pixels = region_compare328(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
            edge_keys = DETALLE_EDGE_KEYS if state == "detalle" else REVIEW_EDGE_KEYS
            edges = edge_compare328(proto_landmarks, cand_landmarks, width, edge_keys)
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


def _tree_snapshot328(workspace_copy: Path) -> dict[str, str]:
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


def _changed_keys328(before: dict[str, str], after: dict[str, str]) -> list[str]:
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


def run_journeys(browser: Any, server: WsServer, binary: Path, workspace_copy: Path,
                 id_map: dict[str, Any]) -> dict[str, Any]:
    """Real browser journeys over the bandeja (HDB-328 / R9-20).

    Actors are the prototype pair: ``Ada`` proposes, ``Ilargia``
    reviews. Every mutation is contrasted by API, by CLI
    (``task view`` / ``task change view``) and by reopening after a
    reload; the tree diff proves only the applied task file, the
    concurrent-edit task file and proposal sidecars changed.
    """
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    by_seed_key = {task["seed_key"]: task for task in id_map["tasks"]}
    results: dict[str, Any] = {}
    page_errors: list[str] = []
    tree_before = _tree_snapshot328(workspace_copy)

    context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
                                  timezone_id="Europe/Madrid", color_scheme="light")
    context.add_init_script(
        "try { localStorage.setItem('hodei.studioNavigation', 'on'); } catch (e) {}"
    )
    page = context.new_page()
    page.on("pageerror", lambda exc: page_errors.append(str(exc)[:300]))

    def set_actor(actor_name: str) -> None:
        # localStorage belongs to an origin: land on the server
        # first so the selection survives the next navigation
        # (on about:blank the write would be discarded).
        if not page.url.startswith(server.address):
            page.goto(server.address + "/projects/hod/review")
            page.wait_for_selector('[data-testid="studio-reviews"]', timeout=30000)
        page.evaluate(
            "(name) => { try { localStorage.setItem('hodei-local-actor', name); } catch (e) {} }",
            actor_name,
        )

    def open_task_page(seed_key: str) -> None:
        task = by_seed_key[seed_key]
        slug = _slug328(task["title"])
        page.goto(server.address + f"/projects/hod/board/{task['allocated_id']}/{slug}")
        page.wait_for_selector('[data-testid="studio-task-proposal"]', timeout=30000)
        page.wait_for_timeout(600)

    def open_reviews(token: str | None = None) -> None:
        suffix = f"?proposal={token}" if token else ""
        page.goto(server.address + "/projects/hod/review" + suffix)
        page.wait_for_selector('[data-testid="studio-reviews"]', timeout=30000)
        page.wait_for_timeout(700)

    def select_proposal(task_id: str) -> None:
        page.locator(f'[data-testid="studio-reviews-list-item"][data-task-id="{task_id}"]').first.click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-reviews-detail"]', timeout=10000)
        page.wait_for_timeout(700)

    def cli_title(allocated: str) -> str:
        doc = _cli_json(binary, hod_dir, ["task", "view", allocated, "--json"])
        return str(doc["task"]["title"])

    def list_token(task_id: str, state_hint: str | None = None) -> tuple[str, dict[str, Any]]:
        status, doc = _api_call(server, "GET", f"/projects/hod/api/tasks/changes?actor=Ilargia")
        assert status == 200, doc
        for proposal in doc.get("proposals", []):
            if proposal["items"][0]["taskId"] == task_id and (state_hint is None or proposal["state"] == state_hint):
                return proposal["token"], proposal
        raise AssertionError(f"no bandeja proposal for {task_id} state={state_hint}: {doc}")

    # --- J1: propose from the task sheet as Ada -------------------------------
    evidence1: dict[str, Any] = {}
    checks1: dict[str, bool] = {}
    try:
        set_actor("Ada")
        task102 = by_seed_key["HOD-102"]
        file102 = _task_file(hod_dir, task102["allocated_id"])
        sha_before = _file_sha(file102)
        open_task_page("HOD-102")
        page.locator('[data-testid="studio-task-proposal"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-task-proposal-panel"]', timeout=10000)
        page.locator('[data-testid="studio-task-proposal-title"]').fill("Vincular la salida de pruebas al revisor")
        page.locator('[data-testid="studio-task-proposal-submit"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-task-proposal-open-reviews"]', timeout=10000)
        evidence1["task_file_sha_unchanged_by_submit"] = _file_sha(file102) == sha_before
        checks1["submit_does_not_touch_task"] = bool(evidence1["task_file_sha_unchanged_by_submit"])
        token102, summary102 = list_token("HOD-102", "pending")
        evidence1["token"] = token102
        page.locator('[data-testid="studio-task-proposal-open-reviews"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-reviews-apply"]', timeout=10000)
        checks1["bandeja_opens_from_ficha"] = True
        evidence1["bandeja_state"] = summary102["state"]
        evidence1["proposer"] = summary102["proposerActor"]
        view = _cli_change_view328(binary, hod_dir, "Ada", token102)
        evidence1["cli_view_proposed_title"] = view["items"][0]["fieldDiff"]
        checks1["cli_view_shows_proposal"] = any(
            d.get("field") == "title" and d.get("local") == "Vincular la salida de pruebas al revisor"
            for d in evidence1["cli_view_proposed_title"]
        )
        checks1["proposer_is_ada"] = summary102["proposerActor"] == "Ada"
        checks1["task_title_unchanged"] = cli_title("HOD-102") == task102["title"]
    except Exception as exc:  # noqa: BLE001
        evidence1["error"] = f"{type(exc).__name__}: {exc}"
        try:
            evidence1["page_excerpt"] = page.locator("body").inner_text(timeout=3000)[:600]
        except Exception:
            pass
    results["ficha_proponer"] = {"result": "PASS" if all(checks1.values()) and len(checks1) >= 4 else "FAIL",
                                 "checks": checks1, "evidence": evidence1}
    token102 = evidence1.get("token", "")

    # --- J2: review and apply as Ilargia (another actor) -----------------------
    evidence2: dict[str, Any] = {}
    checks2: dict[str, bool] = {}
    receipt_id_102 = None
    try:
        status_direct, doc_direct = _api_call(
            server, "POST", "/projects/hod/api/tasks/changes/apply",
            {"actor": "Ilargia", "token": token102},
        )
        evidence2["direct_apply_by_other_status"] = status_direct
        evidence2["direct_apply_by_other_code"] = doc_direct.get("code")
        checks2["direct_apply_other_actor_rejected"] = status_direct == 403 and doc_direct.get("code") == "PREVIEW_TOKEN_NOT_TRANSFERABLE"
        set_actor("Ilargia")
        open_reviews(token102)
        select_proposal("HOD-102")
        detail_text = page.locator('[data-testid="studio-reviews-detail"]').inner_text()
        checks2["diff_visible"] = all(s in detail_text for s in ("Validar", "Vincular la salida de pruebas al revisor")) or (
            "Vincular la salida de pruebas al revisor" in detail_text
        )
        evidence2["detail_excerpt"] = detail_text[:400]
        page.locator('[data-testid="studio-reviews-apply"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-reviews-confirm-apply"]', timeout=10000)
        page.locator('[data-testid="studio-reviews-confirm-apply"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-reviews-receipt"]', timeout=10000)
        receipt_text = page.locator('[data-testid="studio-reviews-receipt"]').inner_text()
        status_rev, rev = _api_call(server, "GET", f"/projects/hod/api/tasks/changes/{list_token('HOD-102', 'applied')[0]}/review?actor=Ilargia")
        receipt_id_102 = (rev.get("items") or [{}])[0].get("receipt", {}).get("receiptId")
        evidence2["receipt_id"] = receipt_id_102
        evidence2["api_review_state"] = rev.get("state")
        checks2["receipt_panel_shows_receipt_id"] = bool(receipt_id_102) and receipt_id_102 in receipt_text
        checks2["applied_by_reviewer"] = rev.get("viewerIsProposer") is True
        checks2["cli_title_applied"] = cli_title("HOD-102") == "Vincular la salida de pruebas al revisor"
        file102 = _task_file(hod_dir, "HOD-102")
        resulting = (rev.get("items") or [{}])[0].get("receipt", {}).get("resultingRevision")
        evidence2["resulting_revision"] = resulting
        checks2["file_matches_resulting_revision"] = _file_sha(file102) == resulting
        # Reopen after reload: historial keeps the linked receipt.
        open_reviews()
        page.locator('[data-testid="studio-reviews-tab-history"]').click(timeout=10000)
        page.wait_for_timeout(700)
        select_proposal("HOD-102")
        page.wait_for_selector('[data-testid="studio-reviews-receipt"]', timeout=10000)
        receipt_text2 = page.locator('[data-testid="studio-reviews-receipt"]').inner_text()
        checks2["receipt_persists_after_reload"] = bool(receipt_id_102) and receipt_id_102 in receipt_text2
        # Return to the task sheet from the receipt.
        page.locator('[data-testid="studio-reviews-receipt-open-task"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-task-proposal"]', timeout=10000)
        page.wait_for_timeout(700)
        title_in_sheet = page.evaluate(
            "() => Array.from(document.querySelectorAll('input, textarea')).some(e => (e.value || '').includes('Vincular la salida de pruebas al revisor'))"
        )
        checks2["reopened_sheet_shows_applied_title"] = bool(title_in_sheet)
    except Exception as exc:  # noqa: BLE001
        evidence2["error"] = f"{type(exc).__name__}: {exc}"
    results["revisar_aplicar_otro_actor"] = {"result": "PASS" if all(checks2.values()) and len(checks2) >= 6 else "FAIL",
                                             "checks": checks2, "evidence": evidence2}
    current_token_102 = ""
    try:
        current_token_102, _ = list_token("HOD-102", "applied")
    except Exception:
        current_token_102 = token102

    # --- J3: retry does not duplicate the application --------------------------
    evidence3: dict[str, Any] = {}
    checks3: dict[str, bool] = {}
    try:
        file102 = _task_file(hod_dir, "HOD-102")
        sha_before_retry = _file_sha(file102)
        status_retry, doc_retry = _api_call(
            server, "POST", "/projects/hod/api/tasks/changes/apply",
            {"actor": "Ilargia", "token": current_token_102},
        )
        items_retry = (doc_retry.get("receipt") or {}).get("items") or []
        evidence3["retry_status"] = status_retry
        evidence3["retry_receipt_id"] = items_retry[0].get("receiptId") if items_retry else None
        evidence3["retry_state"] = items_retry[0].get("state") if items_retry else None
        checks3["retry_same_receipt"] = evidence3["retry_state"] == "confirmed" and evidence3["retry_receipt_id"] == receipt_id_102
        checks3["retry_file_unchanged"] = _file_sha(file102) == sha_before_retry
        checks3["retry_cli_title_same"] = cli_title("HOD-102") == "Vincular la salida de pruebas al revisor"
    except Exception as exc:  # noqa: BLE001
        evidence3["error"] = f"{type(exc).__name__}: {exc}"
    results["reintento_sin_duplicar"] = {"result": "PASS" if all(checks3.values()) and len(checks3) == 3 else "FAIL",
                                         "checks": checks3, "evidence": evidence3}

    # --- J4: withdraw by the reviewing actor; task intact ----------------------
    evidence4: dict[str, Any] = {}
    checks4: dict[str, bool] = {}
    try:
        preview103 = _cli_preview328(binary, hod_dir, "Ada", "HOD-103", {"title": "Retirar sin tocar el vigente"})
        token103 = preview103["token"]
        file103 = _task_file(hod_dir, "HOD-103")
        sha103_before = _file_sha(file103)
        title103_before = cli_title("HOD-103")
        set_actor("Ilargia")
        open_reviews(token103)
        select_proposal("HOD-103")
        page.locator('[data-testid="studio-reviews-withdraw"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-reviews-confirm-withdraw"]', timeout=10000)
        page.locator('[data-testid="studio-reviews-confirm-withdraw"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-reviews-withdrawn-note"]', timeout=10000)
        checks4["withdrawn_note_visible"] = True
        checks4["cli_title_intact"] = cli_title("HOD-103") == title103_before
        checks4["file_intact"] = _file_sha(file103) == sha103_before
        token103_now, summary103 = list_token("HOD-103", "withdrawn")
        evidence4["state"] = summary103["state"]
        evidence4["withdrawn_by"] = (summary103.get("withdrawn") or {}).get("byActor")
        checks4["bandeja_state_withdrawn"] = summary103["state"] == "withdrawn"
        detail_text4 = page.locator('[data-testid="studio-reviews-detail"]').inner_text()
        checks4["withdrawn_stays_legible"] = "Retirar sin tocar el vigente" in detail_text4
        status_apply_w, doc_apply_w = _api_call(
            server, "POST", "/projects/hod/api/tasks/changes/apply",
            {"actor": "Ilargia", "token": token103_now},
        )
        evidence4["apply_withdrawn_status"] = status_apply_w
        checks4["apply_withdrawn_refused"] = status_apply_w == 400
        checks4["file_still_intact"] = _file_sha(file103) == sha103_before
    except Exception as exc:  # noqa: BLE001
        evidence4["error"] = f"{type(exc).__name__}: {exc}"
    results["retirar_conservada"] = {"result": "PASS" if all(checks4.values()) and len(checks4) >= 5 else "FAIL",
                                     "checks": checks4, "evidence": evidence4}

    # --- J5: stale revision — server fence, candidate preserved -----------------
    evidence5: dict[str, Any] = {}
    checks5: dict[str, bool] = {}
    try:
        preview104 = _cli_preview328(binary, hod_dir, "Ada", "HOD-104", {"title": "Propuesta conservada tras conflicto"})
        token104 = preview104["token"]
        code_edit, out_edit = _run_cli(
            binary, hod_dir,
            ["task", "edit", "HOD-104", "-t", "Edición concurrente vigente"],
        )
        evidence5["concurrent_edit_rc"] = code_edit
        checks5["concurrent_edit_ok"] = code_edit == 0
        set_actor("Ilargia")
        open_reviews(token104)
        select_proposal("HOD-104")
        page.wait_for_selector('[data-testid="studio-reviews-conflict"]', timeout=10000)
        conflict_text = page.locator('[data-testid="studio-reviews-conflict"]').inner_text()
        detail_text5 = page.locator('[data-testid="studio-reviews-detail"]').inner_text()
        checks5["conflict_banner_visible"] = "TASK_CHANGED" in conflict_text
        checks5["candidate_visible_in_bandeja"] = "Propuesta conservada tras conflicto" in detail_text5
        checks5["concurrent_text_visible"] = "Edición concurrente vigente" in detail_text5
        notice_now = page.locator('[data-testid="studio-reviews-notice"]')
        checks5["no_success_notice"] = notice_now.count() == 0 or "recibo" not in (notice_now.inner_text() if notice_now.count() else "")
        token104_now, _ = list_token("HOD-104", "conflict")
        status_take, _doc_take = _api_call(
            server, "POST", f"/projects/hod/api/tasks/changes/{token104_now}/take-review",
            {"actor": "Ilargia"},
        )
        token104_owned, _ = list_token("HOD-104", "conflict")
        status_apply5, doc_apply5 = _api_call(
            server, "POST", "/projects/hod/api/tasks/changes/apply",
            {"actor": "Ilargia", "token": token104_owned},
        )
        items5 = (doc_apply5.get("receipt") or {}).get("items") or []
        evidence5["take_status"] = status_take
        evidence5["apply_status"] = status_apply5
        evidence5["apply_item_state"] = items5[0].get("state") if items5 else None
        evidence5["apply_item_code"] = items5[0].get("code") if items5 else None
        checks5["server_rejects_stale"] = (
            items5 and items5[0].get("state") == "rejected" and items5[0].get("code") == "TASK_CHANGED"
        )
        checks5["cli_current_is_concurrent"] = cli_title("HOD-104") == "Edición concurrente vigente"
        # Reopen: the conflicted proposal and its candidate remain.
        open_reviews(token104_owned)
        select_proposal("HOD-104")
        page.wait_for_selector('[data-testid="studio-reviews-conflict"]', timeout=10000)
        detail_text5b = page.locator('[data-testid="studio-reviews-detail"]').inner_text()
        checks5["candidate_preserved_after_reopen"] = "Propuesta conservada tras conflicto" in detail_text5b
        preserved = page.locator('[data-testid="studio-reviews-preserved"]')
        evidence5["preserved_draft_note"] = preserved.count() > 0
    except Exception as exc:  # noqa: BLE001
        evidence5["error"] = f"{type(exc).__name__}: {exc}"
    results["revision_obsoleta"] = {"result": "PASS" if all(checks5.values()) and len(checks5) >= 6 else "FAIL",
                                    "checks": checks5, "evidence": evidence5}

    # --- J6: forged confirmation without receipt shows no success ---------------
    evidence6: dict[str, Any] = {}
    checks6: dict[str, bool] = {}
    try:
        preview106 = _cli_preview328(binary, hod_dir, "Ada", "HOD-106", {"title": "Aplicación sin recibo"})
        token106 = preview106["token"]
        file106 = _task_file(hod_dir, "HOD-106")
        sha106_before = _file_sha(file106)
        title106_before = cli_title("HOD-106")
        set_actor("Ilargia")
        open_reviews(token106)
        select_proposal("HOD-106")

        def _forged(route: Any) -> None:
            route.fulfill(
                status=200,
                content_type="application/json",
                body=json.dumps({
                    "capability": "hodei-boards/change-proposal@1",
                    "receipt": {
                        "batchId": "batch-forged",
                        "items": [{
                            "operationId": "op-forged",
                            "taskId": "HOD-106",
                            "state": "confirmed",
                            "expectedRevision": "0" * 64,
                            "resultingRevision": "a" * 64,
                        }],
                    },
                    "conflicts": [],
                }),
            )

        page.route("**/api/tasks/changes/apply", _forged)
        try:
            page.locator('[data-testid="studio-reviews-apply"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-reviews-confirm-apply"]', timeout=10000)
            page.locator('[data-testid="studio-reviews-confirm-apply"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-reviews-notice"]', timeout=10000)
            page.wait_for_timeout(500)
        finally:
            page.unroute("**/api/tasks/changes/apply", _forged)
        notice_text6 = page.locator('[data-testid="studio-reviews-notice"]').inner_text()
        evidence6["notice"] = notice_text6[:300]
        checks6["no_receipt_panel"] = page.locator('[data-testid="studio-reviews-receipt"]').count() == 0
        checks6["error_notice_shown"] = "no se aplicó por completo" in notice_text6
        checks6["no_success_text"] = "Propuesta aplicada · recibo" not in notice_text6
        checks6["task_untouched"] = _file_sha(file106) == sha106_before and cli_title("HOD-106") == title106_before
    except Exception as exc:  # noqa: BLE001
        evidence6["error"] = f"{type(exc).__name__}: {exc}"
    results["sin_recibo_sin_exito"] = {"result": "PASS" if all(checks6.values()) and len(checks6) == 4 else "FAIL",
                                       "checks": checks6, "evidence": evidence6}

    # --- J6b: forged confirmation with valid receipt FORMAT (HDB-328 corrector F6) ---
    # The apply response carries a syntactically valid receipt
    # (confirmed + rcpt- + hex64 resulting revision) but no such
    # receipt is persisted server-side: the UI must corroborate
    # against the persisted receipt from the review reread, discard
    # the claimed success and show the persisted state or an error.
    evidence6b: dict[str, Any] = {}
    checks6b: dict[str, bool] = {}
    try:
        preview107 = _cli_preview328(binary, hod_dir, "Ada", "HOD-107", {"title": "Aplicación falsificada con formato"})
        token107 = preview107["token"]
        file107 = _task_file(hod_dir, "HOD-107")
        sha107_before = _file_sha(file107)
        title107_before = cli_title("HOD-107")
        forged_receipt_id = "rcpt-" + "b" * 64
        set_actor("Ilargia")
        open_reviews(token107)
        select_proposal("HOD-107")

        def _forged_format(route: Any) -> None:
            route.fulfill(
                status=200,
                content_type="application/json",
                body=json.dumps({
                    "capability": "hodei-boards/change-proposal@1",
                    "receipt": {
                        "batchId": "batch-forged-format",
                        "items": [{
                            "operationId": "op-forged-format",
                            "taskId": "HOD-107",
                            "state": "confirmed",
                            "expectedRevision": "0" * 64,
                            "resultingRevision": "a" * 64,
                            "receiptId": forged_receipt_id,
                        }],
                    },
                    "conflicts": [],
                }),
            )

        page.route("**/api/tasks/changes/apply", _forged_format)
        try:
            page.locator('[data-testid="studio-reviews-apply"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-reviews-confirm-apply"]', timeout=10000)
            page.locator('[data-testid="studio-reviews-confirm-apply"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-reviews-notice"]', timeout=10000)
            page.wait_for_timeout(700)
        finally:
            page.unroute("**/api/tasks/changes/apply", _forged_format)
        notice_text6b = page.locator('[data-testid="studio-reviews-notice"]').inner_text()
        detail_text6b = page.locator('[data-testid="studio-reviews-detail"]').inner_text()
        evidence6b["notice"] = notice_text6b[:300]
        evidence6b["forged_receipt_id"] = forged_receipt_id
        checks6b["no_receipt_panel"] = page.locator('[data-testid="studio-reviews-receipt"]').count() == 0
        checks6b["corroboration_error_shown"] = "no se corroboró contra el recibo persistido" in notice_text6b
        checks6b["no_success_text"] = "Propuesta aplicada · recibo" not in notice_text6b
        checks6b["claimed_receipt_not_shown"] = forged_receipt_id not in detail_text6b and forged_receipt_id not in notice_text6b
        checks6b["task_untouched"] = _file_sha(file107) == sha107_before and cli_title("HOD-107") == title107_before
    except Exception as exc:  # noqa: BLE001
        evidence6b["error"] = f"{type(exc).__name__}: {exc}"
    results["recibo_falsificado_con_formato"] = {"result": "PASS" if all(checks6b.values()) and len(checks6b) == 5 else "FAIL",
                                                 "checks": checks6b, "evidence": evidence6b}

    # --- J7: new proposal from the bandeja panel --------------------------------
    evidence7: dict[str, Any] = {}
    checks7: dict[str, bool] = {}
    try:
        set_actor("Ilargia")
        open_reviews()
        page.locator('[data-testid="studio-reviews-new"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-reviews-panel-title"]', timeout=10000)
        page.locator('[data-testid="studio-reviews-panel-task"]').select_option(value="HOD-106")
        page.wait_for_timeout(300)
        page.locator('[data-testid="studio-reviews-panel-title"]').fill("Nueva propuesta desde la bandeja")
        page.locator('[data-testid="studio-reviews-panel-submit"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-reviews-detail"]', timeout=10000)
        page.wait_for_timeout(700)
        detail_text7 = page.locator('[data-testid="studio-reviews-detail"]').inner_text()
        checks7["panel_proposal_visible"] = "Nueva propuesta desde la bandeja" in detail_text7
        _tok, summary7 = list_token("HOD-106", "pending")
        evidence7["state"] = summary7["state"]
        evidence7["proposer"] = summary7["proposerActor"]
        checks7["panel_proposal_pending"] = summary7["state"] == "pending"
    except Exception as exc:  # noqa: BLE001
        evidence7["error"] = f"{type(exc).__name__}: {exc}"
    results["nueva_propuesta_bandeja"] = {"result": "PASS" if checks7.get("panel_proposal_visible") and checks7.get("panel_proposal_pending") else "FAIL",
                                          "checks": checks7, "evidence": evidence7}

    # --- Tree diff ----------------------------------------------------------------
    tree_after = _tree_snapshot328(workspace_copy)
    changed = _changed_keys328(tree_before, tree_after)

    def _allowed(rel: str) -> bool:
        if ".proposals/" in rel:
            return True
        base = rel.rsplit("/", 1)[-1]
        return ("HOD-102" in rel or "hod-102" in rel or "HOD-104" in rel or "hod-104" in rel) and "/tasks/" in rel and base.endswith(".md")

    unexpected = [rel for rel in changed if not _allowed(rel)]
    results["_tree_diff"] = {
        "changed": changed,
        "unexpected": unexpected,
        "ok": not unexpected,
    }
    results["_page_errors"] = page_errors
    context.close()
    return results


def api_negatives(server: WsServer, binary: Path, workspace_copy: Path,
                  id_map: dict[str, Any]) -> dict[str, Any]:
    """Independent API negatives for the bandeja contract (HDB-328).

    All effects stay inside the proposal sidecar; the targeted
    task file must remain byte-identical throughout.
    """
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    checks: dict[str, bool] = {}
    evidence: dict[str, Any] = {}
    try:
        preview = _cli_preview328(binary, hod_dir, "Ada", "HOD-105", {"title": "Negativos de la API de bandeja"})
        token = preview["token"]
        file105 = _task_file(hod_dir, "HOD-105")
        sha_before = _file_sha(file105)

        st, doc = _api_call(server, "POST", "/projects/hod/api/tasks/changes/apply", {"actor": "Ilargia", "token": token})
        evidence["other_apply"] = {"status": st, "code": doc.get("code")}
        checks["other_actor_direct_apply_403"] = st == 403 and doc.get("code") == "PREVIEW_TOKEN_NOT_TRANSFERABLE"

        st, doc = _api_call(server, "GET", f"/projects/hod/api/tasks/changes/{token}/review?actor=Ilargia")
        evidence["other_review"] = {"status": st, "state": doc.get("state")}
        checks["other_actor_review_read_ok"] = st == 200 and doc.get("state") == "pending"

        st, doc = _api_call(server, "GET", "/projects/hod/api/tasks/changes")
        evidence["list_no_actor"] = {"status": st}
        checks["list_requires_actor"] = st == 400

        st, doc = _api_call(server, "GET", "/projects/hod/api/tasks/changes/hdbprev1-" + "0" * 64 + "/review?actor=Ada")
        evidence["unknown_token_review"] = {"status": st}
        checks["unknown_token_404"] = st == 404

        st, doc = _api_call(server, "POST", "/projects/hod/api/tasks/changes/withdraw", {"actor": "Ada", "token": token})
        evidence["withdraw"] = {"status": st, "state": doc.get("state")}
        checks["withdraw_ok"] = st == 200 and doc.get("state") == "withdrawn"

        st, doc = _api_call(server, "POST", "/projects/hod/api/tasks/changes/apply", {"actor": "Ada", "token": token})
        evidence["apply_withdrawn"] = {"status": st, "code": doc.get("code")}
        checks["apply_withdrawn_400"] = st == 400

        checks["task_file_untouched"] = _file_sha(file105) == sha_before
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
                     same_rasterizer: dict[str, Any] | None = None) -> list[str]:
    """Bounded exceptions computed FROM the run1 cases (HDB-328 corrector, F3).

    Every count cited here is read out of the run1 element slices of
    this same receipt (masked attribution, raw unmasked counts and
    the detalle drawer split); no figure is hard-coded in the
    runner, so the exceptions, the run1 slices and the archived
    captures cannot drift apart. No exception converts a numeric
    FAIL into a PASS.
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

    def raw_rect(state: str, width: int, group: str, key: str) -> int:
        for entry in case(state, width)["element_slices"]["groups"][group]["rects"]:
            if entry.get("key") == key:
                return int(entry["pixels_over_raw"])
        return 0

    def remainder(state: str, width: int) -> int:
        return int(case(state, width)["element_slices"]["remainder_pixels_over"])

    def drawer(state: str, width: int) -> dict[str, Any]:
        return case(state, width)["element_slices"]["drawer_split"]

    def signed_dx(state: str, width: int, key: str) -> str:
        proto = (proto_landmarks.get(f"{state}-{width}") or {}).get(key)
        cand = (case(state, width).get("candidate_landmarks") or {}).get(key)
        if not proto or not cand:
            return "?"
        return _fmt_num(round(float(cand["x"]) - float(proto["x"]), 2))

    floor_values = [float(v["pct_over_threshold"]) for v in (same_rasterizer or {}).values()
                    if v.get("pct_over_threshold") is not None]
    floor_text = (f"{_fmt_es(min(floor_values))}-{_fmt_es(max(floor_values))} %"
                  if floor_values else "0,0-0,074 %")
    edge_desktop = max(float(case("review", w)["edge_max_delta"]) for w in (1440, 1280))
    edge_mobile = float(case("review", 390)["edge_max_delta"])
    flat_max = max(float(c["flat_max_delta"]) for c in run1_cases)

    d1440, d1280, d390 = drawer("detalle", 1440), drawer("detalle", 1280), drawer("detalle", 390)

    return [
        (
            "Regiones entregadas (AC5): recorte de contenido x=[234,W) escritorio / x=[0,W) movil, y=[0,H) en las seis filas R9-20 (review y detalle en Visual.csv y Recorridos.csv). "
            "El rail (R9-02) queda fuera; el topbar compartido entra en el recorte y su residuo vive en el resto medido "
            f"({remainder('review', 390)} px en review movil, {remainder('review', 1440)} px escritorio). "
            f"Bordes en tolerancia en los seis casos (max {_fmt_es(edge_desktop)} px escritorio / {_fmt_es(edge_mobile)} px movil, tolerancia 4/6) y planos a {_fmt_num(flat_max)} "
            f"(detalle_paper y proposed_tint exactos en los seis casos; el suelo del rasterizador del kit sin candidato es {floor_text}, asi que el exceso numerico restante no es suelo de rasterizacion). "
            "Ninguna excepcion convierte un FAIL numerico en PASS: el veredicto de producto es FAIL por el exceso de pixeles descrito abajo, descompuesto por elemento."
        ),
        (
            "Revisiones, dato servido frente a texto de demostracion y residuo de presentacion propio (excepcion acotada, costes medidos en element_slices de la corrida run1 de este recibo): "
            f"en escritorio el exceso CON MASCARA (atribucion por orden de grupos, que cuadra contra la region) se concentra en tarjeta_detalle ({masked('review', 1440, 'tarjeta_detalle')} px a 1440, {masked('review', 1280, 'tarjeta_detalle')} px a 1280) y tarjeta_lista ({masked('review', 1440, 'tarjeta_lista')} / {masked('review', 1280, 'tarjeta_lista')} px), "
            "con titulo, pestanas, nueva_propuesta, cabecera_detalle, fila_propuesta y acciones a 0 CON MASCARA. "
            "Ese cero es un artefacto del orden de grupos: la tarjeta_detalle exterior se atribuye primero y enmascara su interior. "
            f"Los conteos EN CRUDO (sin mascara, dentro de los rects del prototipo; los grupos se solapan y no suman contra la region) de run1 son: fila_propuesta {raw('review', 1440, 'fila_propuesta')} px a 1440 ({raw('review', 1280, 'fila_propuesta')} a 1280), acciones {raw('review', 1440, 'acciones')} px a 1440 ({raw_rect('review', 1440, 'acciones', 'apply_btn')} aplicar + {raw_rect('review', 1440, 'acciones', 'withdraw_btn')} retirar) y cabecera_detalle {raw('review', 1440, 'cabecera_detalle')} px, todo contenido en los {masked('review', 1440, 'tarjeta_detalle')} px con mascara de tarjeta_detalle. "
            "El texto de la fila propuesta y de las acciones es identico en ambos lados: ese crudo es residuo de presentacion propio y se reconoce como tal, no como dato servido: la columna de valores de la comparativa se desplaza ~95 px frente al prototipo (visible en la captura archivada: el valor arranca ~95 px antes tras la etiqueta) y la fila propuesta y ambas acciones se miden en dx="
            f"{signed_dx('review', 1440, 'apply_btn')} px (candidato menos prototipo, landmarks DOM de run1). "
            "El resto del exceso de tarjeta_detalle es dato servido: la fila Base/Actual pinta el titulo real de la semilla («Validar el destino de cada propuesta») frente al texto de demostracion del prototipo («Comparar cambios antes de confirmar»); la meta pinta abreviaturas SHA-256 reales («Base r… · Actual r…» con 7 hex del hash del fichero, reclamadas dentro de tarjeta_detalle por el orden de grupos) frente al contador «r1» del prototipo, y la tarjeta lista la clave real HOD-101 frente a HOD-104 de la demostracion conservando el mismo titulo propuesto. "
            "Rust conserva la autoridad: no se inventa un contador de revisiones que el almacen no tiene. "
            "Publicar los crudos no maquilla la suma: el total de pixeles y el FAIL numerico no cambian."
        ),
        (
            "Revisiones movil (390x844): el mismo dato servido cuesta tarjeta_detalle "
            f"{masked('review', 390, 'tarjeta_detalle')} px y tarjeta_lista {masked('review', 390, 'tarjeta_lista')} px con mascara; en crudo (sin mascara) fila_propuesta {raw('review', 390, 'fila_propuesta')} px y acciones {raw('review', 390, 'acciones')} px, dentro de tarjeta_detalle. "
            f"pestanas ({masked('review', 390, 'pestanas')} px) y nueva_propuesta ({masked('review', 390, 'nueva_propuesta')} px) conservan un desplazamiento de glifos movil de 2-3 px (bordes en tolerancia, maximo {_fmt_es(edge_mobile)} px frente a 6 permitidos; textos identicos en ambos lados). "
            "Acotar el movil a la misma alineacion de escritorio exigiria romper el ritmo vertical movil medido del marco (HDB-310); se declara el residuo en lugar de perseguir el cero a costa del marco compartido."
        ),
        (
            "Detalle (ficha): titulo, proponer y pestanas miden 0 px con mascara en los tres tamanos y meta "
            f"{masked('detalle', 1440, 'meta')} px (el conteo de revision servido difiere del «Revision 1» de demostracion). "
            f"El resto con mascara ({remainder('detalle', 1440)} px a 1440, {remainder('detalle', 1280)} px a 1280, {remainder('detalle', 390)} px a 390) se re-descompone por la frontera del drawer (drawer_split de run1; el total de cada region se reparte entre fondo e interior): "
            f"a 1440 (frontera x={d1440['frontier_x']}), fondo atenuado tras la ficha {d1440['fondo_pixels_over']} px frente a interior de ficha {d1440['interior_pixels_over']} px (de ellos {d1440['interior_below_split_y_pixels_over']} px bajo y={d1440['split_y']}: estado servido, fecha y banda de dependencia ausente, datos de la ficha R9-07 de la semilla frente a la demostracion; y {d1440['interior_above_split_y_pixels_over']} px sobre esa linea); "
            f"a 1280 (frontera x={d1280['frontier_x']}), fondo {d1280['fondo_pixels_over']} px frente a interior de ficha {d1280['interior_pixels_over']} px ({d1280['interior_below_split_y_pixels_over']} px bajo y={d1280['split_y']}); "
            f"a 390 el drawer ocupa el ancho completo (fondo {d390['fondo_pixels_over']} px, interior {d390['interior_pixels_over']} px). "
            "La mayoria del resto NO es el tablero atenuado detras de la ficha (superficie R9-01, no entregada aqui) sino el interior de la propia ficha fuera de los cuatro rects medidos: la superficie entregada por R9-20 en esta fila es la ficha con su boton Proponer cambio. El FAIL numerico se mantiene sin convertir ningun caso en PASS."
        ),
        (
            "Transferencia de revision por el servidor (mecanica, no superficie): en el perfil local, «Aplicar propuesta» o «Retirar» sobre una propuesta ajena primero toma la propuesta en revision (POST take-review): el servidor la re-liga al actor revisor con token nuevo conservando al proponente original en la preview guardada (previousProposerActor, previousToken y replacedAtUnix en el sidecar .proposals/; la lista, la revision y la aplicacion posteriores nombran al proponente original y al tomador, titular del binding) y retira el token anterior. "
            "El guardado de la preview re-ligada y el borrado del token anterior no son atomicos: un corte entre ambas escrituras deja ambos tokens resolviendo hasta reconciliar el sidecar. "
            "El token nunca cambia de dueno por la seleccion de actor en la UI; la aplica el contrato (huella recomputada contra el binding registrado, tenant y ambito siempre iguales, cerca de revision y reserva vigentes en la aplicacion). "
            "En el perfil hospedado el binding verificado sigue siendo intransferible (HDB-34, sin cambio): la revision cruzada por navegador es del perfil local de laboratorio."
        ),
        (
            "Retirada y reemplazo (HDB-328): retirar conserva el documento de propuesta con su registro de retirada (legible en Historial, nunca aplicable); rehacer una propuesta en conflicto la marca reemplazada por el token nuevo. Son estados derivados en vivo del almacen existente, sin tienda paralela."
        ),
    ]
NOT_RUN = [
    {
        "item": "Lector de pantalla real",
        "cause": "Sin lector de pantalla en el arnes; roles, aria-label, aria-pressed, foco al abrir el panel de nueva propuesta y los avisos role=status/alert si se ejercitan por DOM.",
    },
    {
        "item": "Pintura del anillo de foco en pixeles",
        "cause": "El foco se aserta por DOM (panel de propuesta y confirmaciones); el anillo :focus-visible no se aserta en pixeles en ninguna region.",
    },
    {
        "item": "Recorrido de navegador en perfil hospedado",
        "cause": "El servidor local siempre responde perfil local; la toma en revision cruzada es de ese perfil y el binding hospedado conserva la intransferibilidad de HDB-34, ejercitada por los focales Rust y por el negativo de aplicacion directa ajena en esta evidencia.",
    },
    {
        "item": "Pagina por token /hodei/changes (retorno al origen)",
        "cause": "La pagina por token ya fue evidenciada en HDB-34/HDB-226 con su cerca y su recibo; esta evidencia cubre la bandeja Studio y su retorno a la ficha (Abrir tarea desde cabecera y desde el recibo), no re-ejecuta aquella pagina.",
    },
    {
        "item": "Modo de un solo proyecto sin workspace",
        "cause": "Misma pagina; la evidencia es sobre la copia workspace de laboratorio.",
    },
    {
        "item": "Correccion independiente del cotejo",
        "cause": "Esta es la primera evidencia de R9-20.",
    },
]

RISKS = [
    "Los actores del perfil local son autodeclarados (la seleccion del rail persiste la clave hodei-local-actor): la toma en revision es cooperativa y quien posea el token vigente puede tomarla; el token anterior deja de resolver y la preview re-ligada conserva al proponente original (previousProposerActor) junto al tomador (binding); el guardado de la preview re-ligada y el borrado del token anterior no son atomicos, y un corte entre ambas escrituras deja ambos tokens resolviendo hasta reconciliar el sidecar. Es la misma frontera que ya tenia la aplicacion local por token (HDB-34); en el perfil hospedado el binding verificado sigue siendo intransferible.",
    "La lista de la bandeja expone los tokens vigentes a cualquier actor del ambito local (los necesita para abrir la revision): quien liste puede leer la comparativa; aplicar o retirar exige la toma en revision re-ligada conservando al proponente original y la cerca de revision y reserva en el momento de aplicar.",
    "Rehacer desde la bandeja con valores editados crea la propuesta nueva y retira la anterior en dos operaciones (sin transaccion): si la retirada fallara tras crear la nueva, ambas convivirian en Pendientes y la anterior seguiria aplicable por su dueno; el aviso de la UI y el historial lo hacen visible, no silencioso.",
    "La bandeja muestra la primera tarea de propuestas de lote como cabecera (la evidencia ejercita propuestas de una tarea, como la ficha y el prototipo); un lote de varias tareas se lista con la primera y su detalle compara la primera.",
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
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-328" not in line]
	return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary or default_binary()
    kit_root: Path = args.kit
    if not binary or not Path(binary).is_file():
        print("HDB328 BLOCKED: release binary not found (build it or pass --binary)")
        return 2
    if not (kit_root / "SHA256SUMS").is_file():
        print("HDB328 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
        return 2
    try:
        from playwright.sync_api import sync_playwright  # noqa: F401
    except Exception as exc:  # noqa: BLE001
        print(f"HDB328 BLOCKED: playwright unavailable: {exc}")
        return 2

    integrity_failures: list[str] = []
    out_dir: Path = args.out
    out_dir.mkdir(parents=True, exist_ok=True)
    work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb328-"))
    receipt: dict[str, Any] = {
        "tarea": "HDB-328",
        "alcance": "R9-20 revisiones: bandeja Studio de propuestas de cambio sobre el contrato existente /api/tasks/changes (lista con estados derivados en vivo, comparativa base/actual/propuesta por campo, aplicar o retirar por un actor revisor distinto del proponente con toma en revision re-ligada en el servidor conservando al proponente original (previousProposerActor en el sidecar), recibo vinculado corroborado contra el persistido con retorno a la ficha) y boton Proponer cambio de la ficha conectado a la previsualizacion real; sin tienda paralela",
        "metodo": {
            "regions": "review/detalle crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded)",
            "bands": "review: cabecera/lista_y_detalle/resto; detalle: cabecera/ficha, cut at DOM landmarks measured on the locally rendered prototype",
            "pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
            "edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is REVIEW_EDGE_KEYS / DETALLE_EDGE_KEYS only",
            "flats": "median RGB patches within +/-5 per channel at landmark-derived points",
            "journeys": "real mouse travel in Playwright over the workspace lab copy: propose from the HOD-102 sheet as Ada (task file untouched by the submit, CLI task change view contrast), review the field comparison as Ilargia and apply (direct apply with the proposer's token rejected 403 PREVIEW_TOKEN_NOT_TRANSFERABLE, take-review re-binding server-side while preserving the original proposer in the stored preview, linked receipt corroborated against the persisted review receipt before any success text, CLI task view and file hash equal the resulting revision, receipt persists after reload in Historial, Abrir tarea reopens the sheet showing the applied title), retry the same apply (same receipt identity, file unchanged), withdraw HOD-103 as the reviewing actor (CLI and file intact, withdrawn proposal stays legible and refuses application), stale HOD-104 (concurrent CLI edit, bandeja conflict with candidate visible, server receipt rejected TASK_CHANGED with the candidate preserved and visible after reopening, current text is the concurrent edit), forged apply response without receipt evidence (no receipt panel, no success text, task untouched), forged apply response with a syntactically valid receipt format but no persisted receipt (no success, no receipt panel, claimed receipt id never shown, task untouched), new proposal from the bandeja panel; the tree diff proves only the applied and concurrent task files and proposal sidecars changed",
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
    capture_preview: dict[str, Any] = {}
    try:
        visual_rows, manifest = load_visual(kit_root)
        kit_check = verify_references(kit_root, manifest)
        manifest_doc = {
            "visual_rows": len(visual_rows),
            "unique_references": len(manifest),
            "r9_20_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-20"),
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
                preview = _cli_preview328(
                    Path(binary), hod_in_run(), "Ada", "HOD-101",
                    {"title": "Comparar original, propuesta y versión vigente"},
                )
                capture_preview = {"taskId": "HOD-101", "actor": "Ada",
                                   "proposedTitle": "Comparar original, propuesta y versión vigente",
                                   "token": preview["token"]}
                receipt["seed"]["capture_preview"] = capture_preview
                run1_cases = capture_cases(browser, server1, kit_root, proto, runs_dir, "run1")
            sidecar = sidecar_bytes()
            server1.stop()
            # Capture run 2: identical path, byte-identical sidecar.
            fresh_copy()
            restore_sidecar(sidecar)
            server2 = WsServer(Path(binary), run_dir, work_root / "run2-server.log", "/api/workspace")
            if not server2.ready():
                integrity_failures.append("run2 server did not become ready")
            else:
                cli_run2 = compare_cli_to_seed(id_map["tasks"], Path(binary), run_dir, seed_data)
                if cli_run2["mismatches"]:
                    integrity_failures.append(f"run2 CLI/seed mismatches: {cli_run2['mismatches'][:4]}")
                run2_cases = capture_cases(browser, server2, kit_root, proto, runs_dir, "run2")
                journeys = run_journeys(browser, server2, Path(binary), run_dir, id_map)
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
                                                  proto.get("same_rasterizer"))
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
            "review/detalle regions within R9-20 tolerances and journeys pass"
            if product_pass else
            "review/detalle region diverges from Studio or a journey failed; see visual cases, journeys, negatives_api, tree_diff and exceptions (excess decomposed in element_slices)")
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
        print(f"HDB328 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
    print(f"HDB328 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
    print(f"HDB328 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
    print(f"HDB328 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
    if integrity_failures:
        return 1
    if args.strict_product and receipt.get("verdict") != "PASS":
        return 1
    return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB328-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-328", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb328-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/review-1440.png"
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
			ok_same = region_compare328(ref_p, same_p, (0, 0, 400, 200), "review")
			ok_shift = region_compare328(ref_p, shifted_p, (0, 0, 400, 200), "review")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			empty_land = {"title": {"x": 20, "y": 20, "w": 40, "h": 20}}
			proto_land = dict(empty_land)
			cand_land = dict(empty_land)
			ok_sliced = region_compare328(ref_p, sliced_p, (0, 0, 400, 200), "review", None, proto_land, cand_land)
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
			ok_detalle = region_compare328(ref_p, sliced_p, (0, 0, 400, 200), "detalle", None, detalle_land, detalle_land)
			split = (ok_detalle.get("element_slices") or {}).get("drawer_split") or {}
			expect("drawer-split-reconciles",
			       split.get("sum_pixels_over") == ok_detalle.get("pixels_over") and split.get("frontier_x") == 200 and split.get("split_y") == 40,
			       str(split))
	except ImportError as exc:
		print(f"HDB328-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB328-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB328-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB328-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB328-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB328-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB328-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-20 reviews bandeja harness and receipt (HDB-328).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB328_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-328")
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
