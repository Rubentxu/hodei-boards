#!/usr/bin/env python3
"""R9-21 recipes and relays harness and receipt (HDB-332).

Extends the R9 harness family (``hdb331_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the delivered R9-21 surface — the
Recetas y relevos Studio page served by Rust over the existing
local API and the recipe/continuity contracts that already
existed (``sdk/recipe.ts`` HDB-260 batch simulation with limits,
selective confirmation and reconciliation; HDB-259 continuity;
HDB-324 relays; HDB-328 local take with the original proposer
preserved in the sidecar). No new recipe engine and no parallel
store: previewing computes candidates over the served corpus
without writing, preparing mints one shared change preview per
destination project, applying writes only the selected items
with receipts corroborated against the persisted review, and a
relay is a pending proposal by another actor taken into review
by the current actor. Cancelling the preparation panel sends no
request; a foreign token, another project's destination or a
moved revision refuse before any write, and an applied token is
never applied again from the page.

Journeys run real mouse travel as Ilargia over the workspace lab
copy, contrasted with the SDK ``BoardsClient`` over its CLI
transport: simulate a batch recipe in two projects (HOD and PK)
with zero task writes, foreign-token / wrong-destination /
cancelled / code-mode-without-executor refusals, then confirm
only part through the SDK with reconciliation; in the GUI,
preview without writes, cancel a preparation, prepare only the
selected task, download the simulation, apply once (re-applying
by API returns the same receipts and writes nothing new), hand
the remaining proposal capsule to Miren through Relevos (local
take preserving Ilargia as original proposer) and prove the
foreign-token, changed-destination and moved-revision negatives
write nothing. Record files (``backlog/**/*.md``) on disk are
the independent oracle for every write; proposal sidecars are
server state, not record writes, and are declared as such.

Exit-code contract (no false successes), mirroring HDB-331:

- ``0`` — harness integrity holds (references verify, seed/CLI
  agrees, both capture runs agree, journeys executed, negatives
  detected). The product verdict lives in the receipt;
  ``--strict-product`` also exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered region (AC5 tolerances apply only inside it): each
R9-21 state uses the content crop ``x=[234,W)`` desktop /
``x=[0,W)`` mobile, ``y=[0,H)`` (rail R9-02 excluded), for the
six R9-21 rows of ``Visual.csv``/``Recorridos.csv`` (recipes and
simular at three sizes).

Capture determinism: both capture runs execute the pristine seed
at the same workdir path. The shared seed archives numbering
placeholders (``R9-01 placeholder N``) that the prototype seed
does not have; the harness removes those placeholder files from
the lab copy only (declared in ``seed.placeholder_alignment``)
before capturing, exactly as in HDB-330/HDB-331.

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
from hdb309_receipt import WsServer, free_port, inter_woff2_fingerprint, served_inter_fingerprint  # noqa: E402
from hdb311_receipt import _pixel_box, _rect_delta, flat_compare  # noqa: E402

STATES = ["recipes", "simular"]
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
RAIL_WIDTH = 234
MAX_OPERATIONS = 50


def region_box(state: str, width: int, height: int) -> tuple[int, int, int, int]:
	"""Delivered region (x0, y0, x1, y1) for a state at a viewport size."""
	if width <= 390:
		return (0, 0, width, height)
	return (RAIL_WIDTH, 0, width, height)


def edge_tolerance(width: int) -> float:
	return 6.0 if width <= 390 else 4.0


def _rect_bottom(rect: dict[str, Any] | None, fallback: int) -> int:
	if not rect:
		return fallback
	return int(round(float(rect["y"]) + float(rect["h"])))


def _rect_top(rect: dict[str, Any] | None, fallback: int) -> int:
	if not rect:
		return fallback
	return int(round(float(rect["y"])))


def bands_from_landmarks(state: str, landmarks: dict[str, Any], height: int) -> list[tuple[str, int, int]]:
	"""Diagnostic band rows cut at measured prototype landmark edges."""
	form_top = _rect_top(landmarks.get("form_box"), 0)
	result_bottom = _rect_bottom(landmarks.get("result_box"), form_top)
	relays_top = _rect_top(landmarks.get("relays_title"), result_bottom)
	return [
		("cabecera", 0, form_top),
		("formulario", form_top, result_bottom),
		("resultado_relevos", result_bottom, relays_top),
		("resto", relays_top, height),
	]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	form = landmarks.get("form_box")
	if form:
		points["form_paper"] = (form["x"] + form["w"] - 30.0, form["y"] + 12.0)
	preview = landmarks.get("preview_btn")
	if preview:
		points["preview_btn_main"] = (preview["x"] + 8.0, preview["y"] + 8.0)
	result = landmarks.get("result_box")
	if result:
		points["result_paper"] = (result["x"] + result["w"] - 30.0, result["y"] + 12.0)
	return {
		name: (cx, cy)
		for name, (cx, cy) in points.items()
		if 2.0 <= cx <= width - 3.0 and 2.0 <= cy <= height - 3.0
	}


def _one(source: dict[str, Any], key: str) -> list[tuple[str, Any]]:
	rect = source.get(key)
	return [(key, rect)] if rect else []


def _slice_groups(state: str, proto: dict[str, Any], cand: dict[str, Any]) -> list[tuple[str, list[tuple[str, Any]], list[tuple[str, Any]]]]:
	"""Ordered (name, keyed prototype rects, keyed candidate rects) groups.

	Inner elements claim pixels before their outer boxes, so the
	masked attribution stays informative; raw counts are published
	alongside (see ``element_slice_counts``).
	"""
	return [
		("titulo", _one(proto, "title"), _one(cand, "title")),
		("operacion", _one(proto, "recipe_select"), _one(cand, "recipe_select")),
		("ambito", _one(proto, "scope_select"), _one(cand, "scope_select")),
		("boton", _one(proto, "preview_btn"), _one(cand, "preview_btn")),
		("resultado", _one(proto, "result_box"), _one(cand, "result_box")),
		("relevos", _one(proto, "relays_box"), _one(cand, "relays_box")),
	]


def element_slice_counts(diff: Any, box: tuple[int, int, int, int], state: str,
                         proto: dict[str, Any], cand: dict[str, Any]) -> dict[str, Any]:
	"""Masked pixel attribution over prototype element rects, in order.

	Each pixel over the threshold is attributed to the first slice
	group whose rounded prototype rects (clipped to the delivered
	region) contain it, so the groups plus the remainder reconcile
	exactly with the region total even where rects overlap. Raw
	counts (``pixels_over_raw``) count the same rects without the
	claimed mask (overlapping groups, not summable).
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
		"raw_note": (
			"pixels_over_raw (grupo y rect) cuenta sin mascara de reclamacion: "
			"los rects exteriores contienen a los interiores, asi que los "
			"crudos se solapan y no suman contra el total de la region."),
		"remainder_note": (
			"El resto no atribuido a rects del prototipo es inferencia causal (desplazamientos "
			"en huecos entre rects, la cabecera compartida sobre el titulo y el topbar); el "
			"slicer solo mide los grupos."),
	}


def region_compare332(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str = "recipes",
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


RECIPES_EDGE_KEYS = ("title", "recipe_select", "scope_select", "preview_btn", "result_box", "relays_title")


def edge_compare332(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


PROTO_RECIPES_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const main = document.querySelector('#mainContent') || document.body;
  const boxes = Array.from(main.querySelectorAll('.box'));
  const form = boxes.find(b => (b.textContent || '').includes('Recetas de trabajo')) || null;
  const result = document.querySelector('#recipeResult .box') || null;
  const relaysTitle = Array.from(main.querySelectorAll('h2')).find(e => (e.textContent || '').trim() === 'Relevos') || null;
  const relaysBox = relaysTitle ? Array.from(main.querySelectorAll('.box')).find(b => b.compareDocumentPosition(relaysTitle) & Node.DOCUMENT_POSITION_PRECEDING) || null : null;
  const byText = (txt) => Array.from(main.querySelectorAll('button')).find(e => (e.textContent || '').includes(txt)) || null;
  return {
    title: rect(document.querySelector('#workspace h1') || main.querySelector('h1') || document.querySelector('h1')),
    recipe_select: rect(document.querySelector('#recipe')),
    scope_select: rect(document.querySelector('#scopeR')),
    preview_btn: rect(byText('Previsualizar')),
    form_box: rect(form),
    result_box: rect(result),
    relays_title: rect(relaysTitle),
    relays_box: rect(relaysBox),
  };
}
"""

CAND_RECIPES_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  return {
    title: rect(byId('studio-recipes-title')),
    recipe_select: rect(byId('studio-recipes-operation')),
    scope_select: rect(byId('studio-recipes-scope')),
    preview_btn: rect(byId('studio-recipes-preview')),
    form_box: rect(byId('studio-recipes-form')),
    result_box: rect(byId('studio-recipes-result')),
    relays_title: rect(byId('studio-recipes-relays-title')),
    relays_box: rect(byId('studio-recipes-relays')),
  };
}
"""


def _rail_open(page: Any, label: str) -> None:
    nav = page.locator("#rail button", has_text=label).first
    if not nav.is_visible():
        page.locator("#topbar button", has_text="Menú").first.click(timeout=10000)
        page.wait_for_timeout(500)
    nav.click(timeout=10000)


def _proto_open_recipes(page: Any, simulate: bool) -> None:
    _rail_open(page, "Recetas y relevos")
    page.wait_for_selector("#recipe", timeout=10000)
    page.wait_for_timeout(500)
    if simulate:
        page.locator("#mainContent button", has_text="Previsualizar").first.click(timeout=10000)
        page.wait_for_function(
            "() => { const el = document.querySelector('#recipeResult'); return el && el.textContent.includes('candidatas'); }",
            timeout=10000,
        )
        page.wait_for_timeout(600)


def _reference_path(kit_root: Path, state: str, width: int) -> Path:
    if state == "simular":
        return kit_root / "referencia" / "estados" / f"simular-{width}.png"
    return kit_root / "referencia" / "pantallas" / f"recipes-{width}.png"


def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
    """Render the kit prototype states locally: landmarks and raster check."""
    html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
    outdir = workdir / "proto-local"
    outdir.mkdir(parents=True, exist_ok=True)
    landmarks: dict[str, Any] = {}
    screenshots: dict[str, Path] = {}
    openers = {
        "recipes": (lambda page: _proto_open_recipes(page, False), PROTO_RECIPES_LANDMARKS_JS),
        "simular": (lambda page: _proto_open_recipes(page, True), PROTO_RECIPES_LANDMARKS_JS),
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
        cmp_result = region_compare332(reference, shot, box, state)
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
    interactive = {"recipe_select", "scope_select", "preview_btn"}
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
        if row.get("Caso") == "R9-21" and row.get("Estado") == state and int(row.get("Ancho") or 0) == width:
            return kit_root / row["Referencia"]
    return _reference_path(kit_root, state, width)


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
    """Capture the six Visual.csv R9-21 cases (recipes/simular x 3 sizes).

    Both states capture the pristine seed (after the declared
    placeholder alignment of the lab copy): the recipes state has
    not previewed yet and the simular state has just previewed
    with zero candidates on the pristine corpus.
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
            page.goto(server.address + "/projects/hod/recipes")
            page.wait_for_selector('[data-testid="studio-recipes-preview"]', timeout=30000)
            page.wait_for_timeout(700)
            if state == "simular":
                page.locator('[data-testid="studio-recipes-preview"]').click(timeout=10000)
                page.locator('[data-testid="studio-recipes-result"]').get_by_text("candidatas").wait_for(timeout=20000)
                page.wait_for_timeout(700)
            page.evaluate("document.fonts.ready")
            shot = outdir / f"{state}-{width}.png"
            page.screenshot(path=str(shot), animations="disabled")
            cand_landmarks = page.evaluate(CAND_RECIPES_LANDMARKS_JS)
            proto_landmarks = proto["landmarks"][f"{state}-{width}"]
            bands = bands_from_landmarks(state, proto_landmarks, height)
            reference = _visual_reference(kit_root, state, width)
            box = region_box(state, width, height)
            pixels = region_compare332(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
            edges = edge_compare332(proto_landmarks, cand_landmarks, width, RECIPES_EDGE_KEYS)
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
    return json.loads(out[out.index("{"):] if "{" in out else out)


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


def _record_snapshot(project_dir: Path) -> dict[str, str]:
    """SHA-256 of every record file (``backlog/**/*.md``) of a project.

    Proposal sidecars, locks and caches are server state, not
    record writes; this snapshot is the zero-write oracle for
    simulations and refusals, declared as such in the receipt.
    """
    out: dict[str, str] = {}
    root = project_dir / "backlog"
    if not root.is_dir():
        return out
    for path in sorted(root.rglob("*.md")):
        rel = path.relative_to(project_dir).as_posix()
        out[rel] = hashlib.sha256(path.read_bytes()).hexdigest()
    return out


def _changed_keys(before: dict[str, str], after: dict[str, str]) -> list[str]:
    return sorted(k for k in set(before) | set(after) if before.get(k) != after.get(k))


def _frontmatter(path: Path) -> dict[str, Any]:
    """Parse the small frontmatter subset the lifecycle oracle needs."""
    text = path.read_text(encoding="utf-8", errors="replace")
    lines = text.splitlines()
    result: dict[str, Any] = {}
    if not lines or lines[0].strip() != "---":
        return result
    current_key: str | None = None
    for line in lines[1:]:
        if line.strip() == "---":
            break
        item = re.match(r"^\s*-\s+(.+)$", line)
        if item and current_key:
            value = result.setdefault(current_key, [])
            if isinstance(value, list):
                value.append(item.group(1).strip().strip("'\""))
            continue
        match = re.match(r"^([A-Za-z0-9_]+):\s*(.*)$", line)
        if match:
            key, raw = match.group(1), match.group(2).strip()
            current_key = key
            if raw == "":
                result[key] = []
            elif raw.startswith("[") and raw.endswith("]"):
                inner = raw[1:-1].strip()
                result[key] = [part.strip().strip("'\"") for part in inner.split(",") if part.strip()] if inner else []
            else:
                result[key] = raw.strip("'\"")
    return result


def _find_record(project_dir: Path, record_id: str, folders: tuple[str, ...]) -> Path | None:
    """Find a record file by frontmatter id under the given backlog folders."""
    for folder in folders:
        root = project_dir / "backlog" / folder
        if not root.is_dir():
            continue
        for path in sorted(root.rglob("*.md")):
            if _frontmatter(path).get("id") == record_id:
                return path
    return None


def _record_info(project_dir: Path, record_id: str) -> dict[str, Any]:
    path = _find_record(project_dir, record_id, ("tasks", "drafts", "archive/tasks", "completed"))
    if path is None:
        return {"found": False, "id": record_id}
    fm = _frontmatter(path)
    return {
        "found": True, "id": fm.get("id"), "title": fm.get("title"),
        "status": fm.get("status"), "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
        "file": path.relative_to(project_dir).as_posix(),
    }


TASK_FOLDERS = ("tasks", "drafts", "archive/tasks", "archive/drafts", "completed")


def _align_placeholders(hod_dir: Path) -> dict[str, Any]:
    """Remove seed numbering placeholders from the lab copy only (see HDB-331)."""
    archive_tasks = hod_dir / "backlog" / "archive" / "tasks"
    removed: list[str] = []
    kept: list[str] = []
    if archive_tasks.is_dir():
        for path in sorted(archive_tasks.glob("*.md")):
            fm = _frontmatter(path)
            title = str(fm.get("title") or "")
            if title.startswith("R9-01 placeholder"):
                removed.append(path.name)
                path.unlink()
            else:
                kept.append({"file": path.name, "id": fm.get("id"), "title": title})
    return {"removed_placeholder_count": len(removed), "removed_placeholder_files": removed,
            "kept_archived_tasks": kept,
            "note": "placeholders exist only in the lab copy seed; removed there before capture in both runs, declared, never in the product store"}


def _find_record_title(project_dir: Path, title: str, folders: tuple[str, ...]) -> Path | None:
    for folder in folders:
        root = project_dir / "backlog" / folder
        if not root.is_dir():
            continue
        for path in sorted(root.rglob("*.md")):
            if _frontmatter(path).get("title") == title:
                return path
    return None


def _align_dependencies(run_dir: Path, id_map: dict[str, Any], seed_data: dict[str, Any]) -> dict[str, Any]:
    """Restore prototype dependencies the seed builder drops (lab copy only).

    ``build_seed`` recreates the prototype tasks through the CLI;
    cross-project dependencies from ``semilla.json`` do not survive
    that translation (HOD-101/HOD-102 arrive with empty dependency
    lists), so the served corpus would offer candidates the
    prototype corpus blocks. The harness rewrites only the
    ``dependencies`` frontmatter line of the lab copies to the
    served ids of the same prototype titles, declared here —
    the same fixture-alignment discipline as the placeholder
    removal, never applied to any product store.
    """
    by_semilla_id = {task.get("id"): task for task in seed_data.get("tasks", [])}
    project_dirs = {
        1: run_dir / id_map["projects"]["HOD"]["dir"],
        2: run_dir / id_map["projects"]["PK"]["dir"],
        3: run_dir / id_map["projects"]["ND"]["dir"],
    }
    served_id_cache: dict[str, str | None] = {}

    def served_id_for(semilla_task: dict[str, Any]) -> str | None:
        title = str(semilla_task.get("title") or "")
        if title in served_id_cache:
            return served_id_cache[title]
        project_dir = project_dirs.get(int(semilla_task.get("p") or 1))
        found: str | None = None
        if project_dir is not None:
            path = _find_record_title(project_dir, title, TASK_FOLDERS)
            if path is not None:
                value = _frontmatter(path).get("id")
                found = str(value) if value else None
        served_id_cache[title] = found
        return found

    aligned: list[dict[str, Any]] = []
    for semilla_task in seed_data.get("tasks", []):
        deps = semilla_task.get("dep") or []
        if not deps:
            continue
        project_dir = project_dirs.get(int(semilla_task.get("p") or 1))
        if project_dir is None:
            continue
        path = _find_record_title(project_dir, str(semilla_task.get("title") or ""), TASK_FOLDERS)
        if path is None:
            continue
        mapped: list[str] = []
        for dep_id in deps:
            dep_task = by_semilla_id.get(dep_id)
            if dep_task is None:
                continue
            served = served_id_for(dep_task)
            if served and served not in mapped:
                mapped.append(served)
        current = _frontmatter(path).get("dependencies") or []
        if list(current) == mapped:
            continue
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
        out_lines: list[str] = []
        replaced = False
        skip_list = False
        for line in lines:
            if skip_list and re.match(r"^\s*-\s+", line):
                continue
            skip_list = False
            if re.match(r"^dependencies:\s", line) or line.strip() == "dependencies:":
                flow = "[" + ", ".join(mapped) + "]"
                out_lines.append(f"dependencies: {flow}")
                replaced = True
                skip_list = True
                continue
            out_lines.append(line)
        if not replaced:
            # Insert before the closing fence.
            for index in range(len(out_lines) - 1, 0, -1):
                if out_lines[index].strip() == "---":
                    flow = "[" + ", ".join(mapped) + "]"
                    out_lines.insert(index, f"dependencies: {flow}")
                    replaced = True
                    break
        if replaced:
            path.write_text("\n".join(out_lines) + "\n", encoding="utf-8")
            aligned.append({
                "file": path.relative_to(project_dir).as_posix(),
                "id": _frontmatter(path).get("id"),
                "before": list(current), "after": mapped,
            })
    return {
        "aligned_count": len(aligned), "aligned": aligned,
        "note": "build_seed drops cross-project semilla dependencies; restored on lab copies only from semilla.json titles, declared, run1 and run2, never in the product store",
    }


def _create_task(binary: Path, project_dir: Path, title: str) -> tuple[str | None, int, str]:
    tasks_dir = project_dir / "backlog" / "tasks"
    before_names = {p.name for p in tasks_dir.glob("*.md")} if tasks_dir.is_dir() else set()
    code, out = _run_cli(binary, project_dir, ["task", "create", title])
    after_names = {p.name for p in tasks_dir.glob("*.md")} if tasks_dir.is_dir() else set()
    new_names = sorted(after_names - before_names)
    task_id = None
    if len(new_names) == 1:
        task_id = _frontmatter(tasks_dir / new_names[0]).get("id")
    return (str(task_id) if task_id else None), code, out.strip()[-300:]


SDK_ENTRY = """
import { simulateBatchRecipe, applyBatchRecipePlan, reconcileBatchRecipe } from "__SDK__/recipe.ts";
import { BoardsClient, CliTransport, BoardsError } from "__SDK__/client.ts";
import { CATALOG_SCHEMA_VERSION } from "__SDK__/generated/boards.ts";
export { simulateBatchRecipe, applyBatchRecipePlan, reconcileBatchRecipe, BoardsClient, CliTransport, BoardsError, CATALOG_SCHEMA_VERSION };
"""

SDK_STAGE1 = r"""
import { BoardsClient, CliTransport, CATALOG_SCHEMA_VERSION, simulateBatchRecipe, applyBatchRecipePlan } from "./sdk-dist332/bundle.js";
import { writeFileSync } from "node:fs";
const [binary, hodRoot, pkRoot, hodA, hodB, pkTask, planPath] = process.argv.slice(2);
const hod = new BoardsClient(new CliTransport(binary), hodRoot);
const pk = new BoardsClient(new CliTransport(binary), pkRoot);
function codeOf(fn) { try { fn(); return "NO_ERROR"; } catch (e) { return String(e.code ?? e.message ?? e); } }
const plan = simulateBatchRecipe({
  catalogVersion: CATALOG_SCHEMA_VERSION, actor: "Ilargia",
  projects: [
    { client: hod, projectRoot: hodRoot, items: [
      { taskId: hodA, edit: { status: "En curso" } },
      { taskId: hodB, edit: { status: "En curso" } } ] },
    { client: pk, projectRoot: pkRoot, items: [
      { taskId: pkTask, edit: { status: "En curso" } } ] },
  ],
});
writeFileSync(planPath, JSON.stringify(plan));
const negatives = {};
negatives.foreignActor = codeOf(() => applyBatchRecipePlan({
  catalogVersion: CATALOG_SCHEMA_VERSION, actor: "Miren", plan,
  projects: [{ client: hod, projectRoot: hodRoot }, { client: pk, projectRoot: pkRoot }],
}));
negatives.wrongToken = codeOf(() => applyBatchRecipePlan({
  catalogVersion: CATALOG_SCHEMA_VERSION, actor: "Ilargia", plan,
  projects: [{ client: hod, projectRoot: hodRoot, token: "hdbprev1-bogus-token" }, { client: pk, projectRoot: pkRoot }],
}));
negatives.swappedBindings = codeOf(() => applyBatchRecipePlan({
  catalogVersion: CATALOG_SCHEMA_VERSION, actor: "Ilargia", plan,
  projects: [{ client: pk, projectRoot: hodRoot }, { client: hod, projectRoot: pkRoot }],
}));
negatives.cancelledSimulate = codeOf(() => simulateBatchRecipe({
  catalogVersion: CATALOG_SCHEMA_VERSION, actor: "Ilargia", signal: { aborted: true, reason: "cancelled by harness" },
  projects: [{ client: hod, projectRoot: hodRoot, items: [{ taskId: hodA, edit: { status: "En curso" } }] }],
}));
negatives.cancelledApply = codeOf(() => applyBatchRecipePlan({
  catalogVersion: CATALOG_SCHEMA_VERSION, actor: "Ilargia", plan, signal: { aborted: true, reason: "cancelled by harness" },
  projects: [{ client: hod, projectRoot: hodRoot }, { client: pk, projectRoot: pkRoot }],
}));
negatives.codeModeNoExecutor = codeOf(() => simulateBatchRecipe({
  catalogVersion: CATALOG_SCHEMA_VERSION, actor: "Ilargia", mode: "code", code: "return []",
  projects: [{ client: hod, projectRoot: hodRoot, items: [{ taskId: hodA, edit: { status: "En curso" } }] }],
}));
console.log(JSON.stringify({
  writesPerformed: plan.writesPerformed, totalItems: plan.totalItems, totalMutated: plan.totalMutated,
  batchPlanId: plan.batchPlanId, planRevision: plan.planRevision, usage: plan.usage,
  projects: plan.projects.map(p => ({ projectRoot: p.projectRoot, token: p.token, items: p.items.map(i => ({ itemId: i.itemId, taskId: i.taskId, expectedRevision: i.expectedRevision, proposedRevision: i.proposedRevision ?? null, changedFields: i.changedFields, mutated: i.mutated })) })),
  negatives,
}));
"""

SDK_STAGE2 = r"""
import { BoardsClient, CliTransport, CATALOG_SCHEMA_VERSION, applyBatchRecipePlan, reconcileBatchRecipe } from "./sdk-dist332/bundle.js";
import { readFileSync } from "node:fs";
const [binary, hodRoot, pkRoot, planPath] = process.argv.slice(2);
const plan = JSON.parse(readFileSync(planPath, "utf8"));
const hod = new BoardsClient(new CliTransport(binary), hodRoot);
const pk = new BoardsClient(new CliTransport(binary), pkRoot);
const pkProject = plan.projects.find(p => p.projectRoot === pkRoot);
const call = {
  catalogVersion: CATALOG_SCHEMA_VERSION, actor: "Ilargia", plan, expectedPlanRevision: plan.planRevision,
  projects: [{ client: hod, projectRoot: hodRoot }, { client: pk, projectRoot: pkRoot }],
  selected: pkProject.items.map(i => ({ projectRoot: pkRoot, taskId: i.taskId })),
};
const confirm = applyBatchRecipePlan(call);
const recon = reconcileBatchRecipe(plan, confirm);
const confirm2 = applyBatchRecipePlan(call);
const receiptIds = (c) => c.projects.flatMap(p => (p.receipt?.items ?? []).map(i => `${i.taskId}:${i.receiptId}:${i.state}`));
console.log(JSON.stringify({
  selectedItemIds: confirm.selectedItemIds, skippedItemIds: confirm.skippedItemIds,
  reconOk: recon.ok, reconTotals: recon.totals, reconMismatches: recon.mismatches,
  batchIds: confirm.projects.map(p => p.batchId),
  receiptIds: receiptIds(confirm), receiptIdsSecondApply: receiptIds(confirm2),
  secondSelectedItemIds: confirm2.selectedItemIds,
}));
"""


def _sdk_build(work_root: Path) -> tuple[Path, Path]:
    """Bundle the served SDK (recipe + client + generated) with bun."""
    sdk_dir = REPO_ROOT / "crates" / "hodei-boards" / "sdk"
    dist = work_root / "sdk-dist332"
    dist.mkdir(parents=True, exist_ok=True)
    entry = work_root / "sdk-entry332.ts"
    entry.write_text(SDK_ENTRY.replace("__SDK__", str(sdk_dir)), encoding="utf-8")
    build = subprocess.run(
        ["bun", "build", str(entry), "--target=node", f"--outdir={dist}"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False, timeout=180,
    )
    bundle = dist / "bundle.js"
    if build.returncode != 0 or not bundle.is_file():
        # bun names the single entry after the entry file; accept any output.
        candidates = sorted(dist.glob("*.js"))
        if build.returncode == 0 and candidates:
            bundle = candidates[0]
        else:
            raise RuntimeError(f"SDK bundle build failed: {(build.stdout + build.stderr)[-400:]}")
    script1 = work_root / "sdk_stage1.mjs"
    script1.write_text(SDK_STAGE1, encoding="utf-8")
    script2 = work_root / "sdk_stage2.mjs"
    script2.write_text(SDK_STAGE2, encoding="utf-8")
    # Scripts import ./sdk-dist332/bundle.js relative to their own path.
    if bundle.name != "bundle.js":
        shutil.copy2(bundle, dist / "bundle.js")
    return script1, script2


def _run_node(script: Path, args: list[str], cwd: Path) -> tuple[int, dict[str, Any], str]:
    proc = subprocess.run(
        ["node", str(script), *args], cwd=str(cwd),
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False, timeout=180,
    )
    lines = [ln for ln in proc.stdout.splitlines() if ln.strip().startswith("{")]
    doc: dict[str, Any] = {}
    if lines:
        try:
            doc = json.loads(lines[-1])
        except Exception:
            doc = {"_raw": lines[-1][:400]}
    return proc.returncode, doc, proc.stderr.strip()[-400:]


def run_journeys(browser: Any, server: WsServer, binary: Path, workspace_copy: Path,
                 id_map: dict[str, Any], work_root: Path) -> tuple[dict[str, Any], WsServer]:
    """Recipes/relays journeys as Ilargia over the lab copy (HDB-332 / R9-21).

    Record files (``backlog/**/*.md``) are the independent oracle:
    simulations, cancellations and refusals must leave them byte
    identical; only the confirmed selections may change, each in
    its own project. The SDK contrast drives the real
    ``simulateBatchRecipe``/``applyBatchRecipePlan`` over the CLI
    transport against the HOD and PK copies.
    """
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    pk_dir = workspace_copy / id_map["projects"]["PK"]["dir"]
    nd_dir = workspace_copy / id_map["projects"]["ND"]["dir"]
    journeys: dict[str, Any] = {}
    page_errors: list[str] = []
    initial = {
        "HOD": _record_snapshot(hod_dir),
        "PK": _record_snapshot(pk_dir),
        "ND": _record_snapshot(nd_dir),
    }
    expected_changed: set[str] = set()

    def mark_expected(project_dir: Path, record_id: str) -> None:
        info = _record_info(project_dir, record_id)
        if info.get("file"):
            prefix = {hod_dir: "HOD", pk_dir: "PK", nd_dir: "ND"}[project_dir]
            expected_changed.add(f"{prefix}:{info['file']}")

    # Journey fixture tasks (CLI-created, Pendiente, no dependencies).
    try:
        id_a, code_a, _ = _create_task(binary, hod_dir, "Receta HDB-332 A")
        id_b, code_b, _ = _create_task(binary, hod_dir, "Receta HDB-332 B")
        id_c, code_c, _ = _create_task(binary, hod_dir, "Receta HDB-332 C")
        id_p, code_p, _ = _create_task(binary, pk_dir, "Receta HDB-332 PK")
        id_p2, code_p2, _ = _create_task(binary, pk_dir, "Receta HDB-332 PK2")
        for directory, record_id in ((hod_dir, id_a), (hod_dir, id_b), (hod_dir, id_c), (pk_dir, id_p), (pk_dir, id_p2)):
            if record_id:
                mark_expected(directory, record_id)
        journeys["_fixture"] = {
            "hod_a": id_a, "hod_b": id_b, "hod_c": id_c, "pk": id_p, "pk2": id_p2,
            "cli_exits": [code_a, code_b, code_c, code_p, code_p2],
        }
        if not all([id_a, id_b, id_c, id_p, id_p2]) or any(c != 0 for c in (code_a, code_b, code_c, code_p, code_p2)):
            raise RuntimeError("fixture task creation failed")
    except Exception as exc:  # noqa: BLE001
        journeys["fixture"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}
        journeys["_tree_diff"] = {"ok": False, "changed": [], "unexpected": ["fixture-failed"]}
        journeys["_page_errors"] = page_errors
        return journeys, server
    id_a, id_b, id_c, id_p = journeys["_fixture"]["hod_a"], journeys["_fixture"]["hod_b"], journeys["_fixture"]["hod_c"], journeys["_fixture"]["pk"]
    id_p2 = journeys["_fixture"]["pk2"]

    # --- SDK stage 1: two-project simulation + negatives, zero record writes.
    plan_path = work_root / "sdk-plan.json"
    try:
        script1, script2 = _sdk_build(work_root)
        before_hod = _record_snapshot(hod_dir)
        before_pk = _record_snapshot(pk_dir)
        # The SDK recipe binding scope is the canonical backlog dir (local_binding).
        rc1, stage1, err1 = _run_node(
            script1, [str(binary), str(hod_dir / "backlog"), str(pk_dir / "backlog"), id_a, id_b, id_p, str(plan_path)], work_root,
        )
        zero_writes_stage1 = _record_snapshot(hod_dir) == before_hod and _record_snapshot(pk_dir) == before_pk
        expected_negatives = {
            "foreignActor": "FOREIGN_PREVIEW",
            "wrongToken": "FOREIGN_PREVIEW",
            "swappedBindings": "RECIPE_PROJECT_MISMATCH",
            "cancelledSimulate": "RECIPE_CANCELLED",
            "cancelledApply": "RECIPE_CANCELLED",
            "codeModeNoExecutor": "ISOLATED_EXECUTOR_UNAVAILABLE",
        }
        negatives_ok = (stage1.get("negatives") or {}) == expected_negatives
        journeys["sdk-simular-dos-proyectos-sin-cambios"] = {
            "result": "PASS" if (rc1 == 0 and stage1.get("writesPerformed") == 0
                                 and stage1.get("totalItems") == 3 and zero_writes_stage1
                                 and negatives_ok) else "FAIL",
            "exit": rc1, "stderr_tail": err1,
            "writesPerformed": stage1.get("writesPerformed"),
            "totalItems": stage1.get("totalItems"), "totalMutated": stage1.get("totalMutated"),
            "batchPlanId": stage1.get("batchPlanId"), "planRevision": stage1.get("planRevision"),
            "usage": stage1.get("usage"), "projects": stage1.get("projects"),
            "negatives": stage1.get("negatives"), "expected_negatives": expected_negatives,
            "zero_record_writes": zero_writes_stage1,
        }

        # --- SDK stage 2: confirm only the PK part; reconcile; re-apply is a no-op repeat.
        before_hod2 = _record_snapshot(hod_dir)
        before_pk2 = _record_snapshot(pk_dir)
        rc2, stage2, err2 = _run_node(
            script2, [str(binary), str(hod_dir / "backlog"), str(pk_dir / "backlog"), str(plan_path)], work_root,
        )
        after_hod2 = _record_snapshot(hod_dir)
        after_pk2 = _record_snapshot(pk_dir)
        pk_changed = _changed_keys(before_pk2, after_pk2)
        pk_info = _record_info(pk_dir, id_p)
        journeys["sdk-confirmar-solo-parte"] = {
            "result": "PASS" if (rc2 == 0 and stage2.get("reconOk") is True
                                 and (stage2.get("reconTotals") or {}).get("selected") == 1
                                 and (stage2.get("reconTotals") or {}).get("skipped") == 2
                                 and (stage2.get("reconTotals") or {}).get("confirmed") == 1
                                 and after_hod2 == before_hod2
                                 and pk_changed == [pk_info.get("file")]
                                 and pk_info.get("status") == "En curso"
                                 and stage2.get("receiptIds") == stage2.get("receiptIdsSecondApply")
                                 and len(stage2.get("receiptIds") or []) == 1) else "FAIL",
            "exit": rc2, "stderr_tail": err2,
            "selectedItemIds": stage2.get("selectedItemIds"),
            "skippedItemIds": stage2.get("skippedItemIds"),
            "reconOk": stage2.get("reconOk"), "reconTotals": stage2.get("reconTotals"),
            "reconMismatches": stage2.get("reconMismatches"),
            "batchIds": stage2.get("batchIds"),
            "receiptIds": stage2.get("receiptIds"),
            "receiptIdsSecondApply": stage2.get("receiptIdsSecondApply"),
            "hod_unchanged": after_hod2 == before_hod2,
            "pk_changed_files": pk_changed, "pk_status": pk_info.get("status"),
        }
    except Exception as exc:  # noqa: BLE001
        journeys["sdk-simular-dos-proyectos-sin-cambios"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}
        journeys["sdk-confirmar-solo-parte"] = {"result": "FAIL", "detail": "stage1 failed"}
        script2 = None

    # --- GUI: preview without writes, cancel, prepare selected only, download, apply once.
    context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
                                  timezone_id="Europe/Madrid", color_scheme="light")
    context.add_init_script(
        "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
        "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
    )

    def new_page(ctx: Any) -> Any:
        page = ctx.new_page()
        page.on("pageerror", lambda exc: page_errors.append(str(exc)))
        return page

    def open_recipes(page: Any, base: str | None = None) -> None:
        page.goto((base or server.address) + "/projects/hod/recipes")
        page.wait_for_selector('[data-testid="studio-recipes-preview"]', timeout=30000)
        page.wait_for_timeout(700)

    ui_token: str | None = None
    try:
        page = new_page(context)
        open_recipes(page)
        # Todos los proyectos: the PK fixture appears as a candidate.
        page.locator('[data-testid="studio-recipes-scope"]').select_option("all", timeout=10000)
        page.locator('[data-testid="studio-recipes-preview"]').click(timeout=10000)
        page.locator('[data-testid="studio-recipes-result"]').get_by_text("Receta HDB-332 PK2").wait_for(timeout=20000)
        todos_limits = page.locator('[data-testid="studio-recipes-limits"]').inner_text(timeout=10000)
        # Back to the active project for the selective flow.
        page.locator('[data-testid="studio-recipes-scope"]').select_option("active", timeout=10000)
        snap0 = _record_snapshot(hod_dir)
        page.locator('[data-testid="studio-recipes-preview"]').click(timeout=10000)
        page.locator(f'[data-testid="studio-recipes-open-{id_a}"]').wait_for(timeout=20000)
        page.locator(f'[data-testid="studio-recipes-open-{id_b}"]').wait_for(timeout=20000)
        unchanged_preview = _record_snapshot(hod_dir) == snap0
        limits_text = page.locator('[data-testid="studio-recipes-limits"]').inner_text(timeout=10000)
        # Select only A: uncheck every other candidate the served corpus yields.
        checks = page.locator('[data-testid^="studio-recipes-select-"]')
        for index in range(checks.count()):
            box = checks.nth(index)
            testid = box.get_attribute("data-testid") or ""
            if testid != f"studio-recipes-select-{id_a}" and box.is_checked():
                box.click(timeout=10000)
        page.locator('[data-testid="studio-recipes-prepare"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-recipes-confirm"]', timeout=10000)
        page.locator('[data-testid="studio-recipes-cancel-prepare"]').click(timeout=10000)
        page.wait_for_timeout(500)
        panel_after_cancel = page.locator('[data-testid="studio-recipes-confirm"]').count()
        tokens_after_cancel = page.locator('[data-testid="studio-recipes-tokens"]').count()
        unchanged_cancel = _record_snapshot(hod_dir) == snap0
        # Prepare for real: tokens minted, records untouched.
        page.locator('[data-testid="studio-recipes-prepare"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-recipes-confirm"]', timeout=10000)
        page.locator('[data-testid="studio-recipes-confirm-prepare"]').click(timeout=10000)
        page.locator('[data-testid="studio-recipes-tokens"]').get_by_text("hdbprev1-").wait_for(timeout=25000)
        tokens_text = page.locator('[data-testid="studio-recipes-tokens"]').inner_text(timeout=10000)
        match = re.search(r"hdbprev1-[A-Za-z0-9\-]+", tokens_text)
        ui_token = match.group(0) if match else None
        unchanged_prepare = _record_snapshot(hod_dir) == snap0
        # Download the simulation: A selected, B not.
        with page.expect_download(timeout=15000) as download_info:
            page.locator('[data-testid="studio-recipes-download"]').click(timeout=10000)
        download = download_info.value
        download_path = work_root / "simulacion-ui.json"
        download.save_as(str(download_path))
        sim_doc = json.loads(download_path.read_text(encoding="utf-8"))
        sim_items = {entry.get("taskId"): entry for entry in (sim_doc.get("items") or [])}
        download_ok = (
            sim_items.get(id_a, {}).get("selected") is True
            and sim_items.get(id_b, {}).get("selected") is False
            and sim_items.get(id_c, {}).get("selected") is False
            and sim_doc.get("escrituras") == 0
        )
        # Apply once: only A moves.
        page.locator('[data-testid="studio-recipes-apply"]').click(timeout=10000)
        page.wait_for_function(
            "() => { const el = document.querySelector('[data-testid=\"studio-recipes-notice\"]'); "
            "return el && el.textContent.includes('recibos confirmados'); }",
            timeout=25000,
        )
        page.wait_for_timeout(500)
        apply_disabled = page.locator('[data-testid="studio-recipes-apply"]').is_disabled()
        info_a = _record_info(hod_dir, id_a)
        info_b = _record_info(hod_dir, id_b)
        journeys["gui-previsualizar-cancelar-preparar-aplicar"] = {
            "result": "PASS" if ("PipelineK" in todos_limits and unchanged_preview
                                 and panel_after_cancel == 0 and tokens_after_cancel == 0
                                 and unchanged_cancel and ui_token and unchanged_prepare
                                 and download_ok and apply_disabled
                                 and info_a.get("status") == "En curso"
                                 and info_b.get("status") == "Pendiente") else "FAIL",
            "todos_limits": todos_limits, "limits": limits_text,
            "unchanged_while_preview": unchanged_preview,
            "panel_after_cancel": panel_after_cancel, "tokens_after_cancel": tokens_after_cancel,
            "unchanged_after_cancel": unchanged_cancel,
            "token": ui_token, "unchanged_while_prepared": unchanged_prepare,
            "download": {"ok": download_ok, "escrituras": sim_doc.get("escrituras"),
                         "selected": {k: v.get("selected") for k, v in sim_items.items()}},
            "apply_disabled_after": apply_disabled,
            "a": info_a, "b": info_b,
        }
        page.close()
    except Exception as exc:  # noqa: BLE001
        journeys["gui-previsualizar-cancelar-preparar-aplicar"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}

    # --- No repetir exitos: re-applying the same token returns the same receipts, writes nothing.
    try:
        if not ui_token:
            raise RuntimeError("no UI token from the gui journey")
        snap0 = _record_snapshot(hod_dir)
        status, doc = _api_call(server, "POST", "/projects/hod/api/tasks/changes/apply",
                                {"actor": "Ilargia", "token": ui_token})
        items = ((doc.get("receipt") or {}).get("items") or [])
        _, review_doc = _api_call(server, "GET", f"/projects/hod/api/tasks/changes/{ui_token}/review?actor=Ilargia")
        persisted = (review_doc.get("items") or [{}])[0].get("receipt") or {}
        unchanged = _record_snapshot(hod_dir) == snap0
        journeys["no-repetir-exitos"] = {
            "result": "PASS" if (status == 200 and items and persisted.get("receiptId") == items[0].get("receiptId")
                                 and persisted.get("resultingRevision") == items[0].get("resultingRevision")
                                 and unchanged) else "FAIL",
            "http": status, "receipt": items[0] if items else None,
            "persisted_receipt_id": persisted.get("receiptId"), "unchanged": unchanged,
        }
    except Exception as exc:  # noqa: BLE001
        journeys["no-repetir-exitos"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}

    # --- Relay: Ilargia mints for B; Miren takes the capsule in Relevos and applies.
    try:
        status_mint, mint_doc = _api_call(
            server, "POST", "/projects/hod/api/tasks/changes/preview",
            {"actor": "Ilargia", "items": [{"taskId": id_b, "edit": {"status": "En curso"}}]},
        )
        relay_token = mint_doc.get("token") if status_mint == 200 else None
        if not relay_token:
            raise RuntimeError(f"relay mint failed http={status_mint} {mint_doc}")
        snap0 = _record_snapshot(hod_dir)
        context2 = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
                                       timezone_id="Europe/Madrid", color_scheme="light")
        context2.add_init_script(
            "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
            "localStorage.setItem('hodei-local-actor', 'Miren'); } catch (e) {}"
        )
        page2 = new_page(context2)
        open_recipes(page2)
        relay_testid = f"studio-recipes-relay-{id_b}"
        page2.locator(f'[data-testid="{relay_testid}"]').wait_for(timeout=20000)
        page2.locator(f'[data-testid="{relay_testid}"]').click(timeout=10000)
        page2.wait_for_selector('[data-testid="studio-recipes-relay-panel"]', timeout=15000)
        page2.locator('[data-testid="studio-recipes-relay-panel"]').get_by_text("Cápsula ctx-").wait_for(timeout=20000)
        panel_text = page2.locator('[data-testid="studio-recipes-relay-panel"]').inner_text(timeout=10000)
        unchanged_before_take = _record_snapshot(hod_dir) == snap0
        page2.locator('[data-testid="studio-recipes-relay-apply"]').click(timeout=10000)
        page2.wait_for_function(
            "() => { const el = document.querySelector('[data-testid=\"studio-recipes-notice\"]'); "
            "return el && el.textContent.includes('Relevo aplicado'); }",
            timeout=25000,
        )
        page2.wait_for_timeout(500)
        page2.close()
        context2.close()
        info_b = _record_info(hod_dir, id_b)
        _, list_doc = _api_call(server, "GET", "/projects/hod/api/tasks/changes?actor=Miren")
        applied_entry = None
        for entry in (list_doc.get("proposals") or []):
            if entry.get("state") == "applied" and (entry.get("items") or [{}])[0].get("taskId") == id_b:
                applied_entry = entry
        journeys["relevo-capsula-a-otro-actor"] = {
            "result": "PASS" if (unchanged_before_take and "Cápsula" in panel_text
                                 and info_b.get("status") == "En curso"
                                 and applied_entry and applied_entry.get("originalProposerActor") == "Ilargia") else "FAIL",
            "mint_http": status_mint, "panel_has_capsule": "Cápsula" in panel_text,
            "unchanged_before_take": unchanged_before_take,
            "b": info_b,
            "applied_proposal": {
                "state": (applied_entry or {}).get("state"),
                "proposerActor": (applied_entry or {}).get("proposerActor"),
                "originalProposerActor": (applied_entry or {}).get("originalProposerActor"),
            } if applied_entry else None,
        }
    except Exception as exc:  # noqa: BLE001
        journeys["relevo-capsula-a-otro-actor"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}

    # --- Negatives: foreign token, changed destination, moved revision.
    try:
        negatives: dict[str, Any] = {}
        status_mint, mint_doc = _api_call(
            server, "POST", "/projects/hod/api/tasks/changes/preview",
            {"actor": "Ilargia", "items": [{"taskId": id_c, "edit": {"status": "En curso"}}]},
        )
        token_c = mint_doc.get("token") if status_mint == 200 else None
        if not token_c:
            raise RuntimeError(f"negative mint failed http={status_mint} {mint_doc}")
        snap_c = _record_snapshot(hod_dir)
        st_foreign, doc_foreign = _api_call(server, "POST", "/projects/hod/api/tasks/changes/apply",
                                            {"actor": "Miren", "token": token_c})
        negatives["foreign_apply"] = {"http": st_foreign, "code": doc_foreign.get("code"),
                                      "unchanged": _record_snapshot(hod_dir) == snap_c}
        st_cross, doc_cross = _api_call(server, "POST", "/projects/pk/api/tasks/changes/apply",
                                        {"actor": "Ilargia", "token": token_c})
        negatives["cross_project_apply"] = {"http": st_cross, "code": doc_cross.get("code"),
                                            "unchanged": _record_snapshot(hod_dir) == snap_c}
        code_edit, out_edit = _run_cli(binary, hod_dir, ["task", "edit", id_c, "-t", "Receta HDB-332 C movida"])
        mark_expected(hod_dir, id_c)
        snap_moved = _record_snapshot(hod_dir)
        st_moved, doc_moved = _api_call(server, "POST", "/projects/hod/api/tasks/changes/apply",
                                        {"actor": "Ilargia", "token": token_c})
        moved_items = ((doc_moved.get("receipt") or {}).get("items") or [])
        info_c = _record_info(hod_dir, id_c)
        negatives["moved_revision_apply"] = {
            "http": st_moved, "edit_exit": code_edit, "edit_tail": out_edit.strip()[-200:],
            "receipt_states": [entry.get("state") for entry in moved_items],
            "receipt_codes": [entry.get("code") for entry in moved_items],
            "disk": info_c,
        }
        foreign_ok = st_foreign >= 400 and negatives["foreign_apply"]["unchanged"]
        cross_ok = st_cross >= 400 and negatives["cross_project_apply"]["unchanged"]
        moved_ok = (
            code_edit == 0 and info_c.get("title") == "Receta HDB-332 C movida"
            and info_c.get("status") == "Pendiente"
            and not all(entry.get("state") == "confirmed" for entry in moved_items)
        )
        journeys["negativos-token-destino-revision"] = {
            "result": "PASS" if (foreign_ok and cross_ok and moved_ok) else "FAIL",
            "foreign_ok": foreign_ok, "cross_ok": cross_ok, "moved_ok": moved_ok,
            "negatives": negatives,
        }
    except Exception as exc:  # noqa: BLE001
        journeys["negativos-token-destino-revision"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}

    # --- SDK/CLI reread of the GUI-applied task A.
    try:
        info_a = _record_info(hod_dir, id_a)
        cli_doc = _cli_json(binary, hod_dir, ["task", "view", id_a, "--json"])
        cli_title = cli_doc.get("title") or (cli_doc.get("task") or {}).get("title")
        cli_status = cli_doc.get("status") or (cli_doc.get("task") or {}).get("status")
        work_root_local = workspace_copy.parent
        sdk_script = work_root_local / "sdk_read332.mjs"
        sdk_script.write_text(
            "import { BoardsClient, CliTransport } from \"./sdk-dist332/bundle.js\";\n"
            "const client = new BoardsClient(new CliTransport(process.argv[2]), process.argv[3]);\n"
            "const r = client.executeDeclarative({ op: \"task.view\", payload: { id: process.argv[4] }, profile: \"read\" });\n"
            "console.log(JSON.stringify({ status: r.status, code: r.code, id: r.data?.task?.id ?? r.data?.id ?? null, title: r.data?.task?.title ?? r.data?.title ?? null, taskStatus: r.data?.task?.status ?? r.data?.status ?? null, dataKeys: r.data ? Object.keys(r.data) : [] }));\n",
            encoding="utf-8",
        )
        sdk_proc = subprocess.run(
            ["node", str(sdk_script), str(binary), str(hod_dir), id_a],
            cwd=str(work_root), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False, timeout=120,
        )
        sdk_lines = [ln for ln in sdk_proc.stdout.splitlines() if ln.strip().startswith("{")]
        sdk_doc = json.loads(sdk_lines[-1]) if sdk_lines else {}
        journeys["releer-sdk-cli"] = {
            "result": "PASS" if (cli_title == info_a.get("title") and cli_status == info_a.get("status")
                                 and sdk_doc.get("id") == id_a and sdk_doc.get("title") == info_a.get("title")) else "FAIL",
            "id": id_a, "disk": info_a, "cli_title": cli_title, "cli_status": cli_status,
            "sdk": sdk_doc, "sdk_exit": sdk_proc.returncode,
            "sdk_stderr_tail": sdk_proc.stderr.strip()[-300:],
        }
    except Exception as exc:  # noqa: BLE001
        journeys["releer-sdk-cli"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}

    context.close()
    final = {
        "HOD": _record_snapshot(hod_dir),
        "PK": _record_snapshot(pk_dir),
        "ND": _record_snapshot(nd_dir),
    }
    changed_all: list[str] = []
    for prefix in ("HOD", "PK", "ND"):
        for rel in _changed_keys(initial[prefix], final[prefix]):
            changed_all.append(f"{prefix}:{rel}")
    unexpected = sorted(set(changed_all) - expected_changed)
    journeys["_tree_diff"] = {
        "ok": not unexpected and final["ND"] == initial["ND"],
        "scope": "record files backlog/**/*.md per project (proposal sidecars are server state, declared)",
        "changed": changed_all, "expected_changed": sorted(expected_changed),
        "unexpected": unexpected,
        "nd_unchanged": final["ND"] == initial["ND"],
    }
    journeys["_page_errors"] = page_errors[:20]
    return journeys, server


def api_negatives(server: WsServer, binary: Path, workspace_copy: Path,
                  id_map: dict[str, Any]) -> dict[str, Any]:
    """API-level negatives around the proposal transports (HDB-332)."""
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    checks: dict[str, bool] = {}
    details: dict[str, Any] = {}
    before = _record_snapshot(hod_dir)
    status, doc = _api_call(server, "POST", "/projects/hod/api/tasks/changes/preview",
                            {"actor": "Ilargia", "items": []})
    checks["preview_empty_items_rejected"] = status >= 400 and _record_snapshot(hod_dir) == before
    details["preview_empty_items"] = {"http": status, "code": doc.get("code"), "error": doc.get("error")}
    status2, doc2 = _api_call(server, "POST", "/projects/hod/api/tasks/changes/apply",
                              {"actor": "Ilargia", "token": "hdbprev1-no-existe"})
    checks["apply_unknown_token_rejected"] = status2 >= 400 and _record_snapshot(hod_dir) == before
    details["apply_unknown_token"] = {"http": status2, "code": doc2.get("code"), "error": doc2.get("error")}
    status3, doc3 = _api_call(server, "GET", "/projects/hod/api/tasks/changes/hdbprev1-no-existe/review?actor=Ilargia")
    checks["review_unknown_token_rejected"] = status3 >= 400
    details["review_unknown_token"] = {"http": status3, "code": doc3.get("code"), "error": doc3.get("error")}
    status4, doc4 = _api_call(server, "POST", "/projects/pk/api/tasks/changes/apply",
                              {"actor": "Ilargia", "token": "hdbprev1-no-existe"})
    checks["cross_project_unknown_token_rejected"] = status4 >= 400 and _record_snapshot(hod_dir) == before
    details["cross_project_apply"] = {"http": status4, "code": doc4.get("code"), "error": doc4.get("error")}
    return {"checks": checks, "detail": details}


def _fmt_num(value: Any) -> str:
    number = float(value)
    return str(int(number)) if number == int(number) else f"{number:g}"


def _fmt_es(value: float) -> str:
    text = f"{float(value):g}".replace(".", ",")
    return text if "," in text else text + ",0"


def build_exceptions(run1_cases: list[dict[str, Any]], proto_landmarks: dict[str, Any],
                       same_rasterizer: dict[str, Any] | None, kit_root: Path) -> dict[str, Any]:
    """Measured exceptions for the recipes region (run1 slices)."""
    def case(state: str, width: int) -> dict[str, Any]:
        for entry in run1_cases:
            if entry.get("state") == state and entry.get("width") == width:
                return entry
        return {}

    def masked(state: str, width: int, name: str) -> int:
        slices = (case(state, width).get("element_slices") or {}).get("groups") or {}
        return int((slices.get(name) or {}).get("pixels_over") or 0)

    def remainder(state: str, width: int) -> int:
        return int((case(state, width).get("element_slices") or {}).get("remainder_pixels_over") or 0)

    floor_values = [float(v["pct_over_threshold"]) for v in (same_rasterizer or {}).values()
                    if v.get("pct_over_threshold") is not None]
    floor_text = (f"{_fmt_es(min(floor_values))}-{_fmt_es(max(floor_values))} %"
                  if floor_values else "sin suelo medido")
    edge_desktop = max(float(case(s, w).get("edge_max_delta") or 0) for s in STATES for w in (1440, 1280))
    edge_mobile = max(float(case(s, 390).get("edge_max_delta") or 0) for s in STATES)
    flat_max = max(float(c.get("flat_max_delta") or 0) for c in run1_cases) if run1_cases else 0.0

    return {
        "region": (
            "recetas y simular en recorte de contenido x=[234,W) escritorio / x=[0,W) movil, y=[0,H), "
            "para las seis filas R9-21 (Visual.csv y Recorridos.csv); el rail (R9-02) queda fuera "
            f"y el topbar compartido entra en el recorte, con su residuo en el resto medido "
            f"(recipes: {remainder('recipes', 1440)} px a 1440, {remainder('recipes', 1280)} px a 1280, {remainder('recipes', 390)} px a 390; "
            f"simular: {remainder('simular', 1440)} px a 1440, {remainder('simular', 1280)} px a 1280, {remainder('simular', 390)} px a 390). "
            f"Bordes en tolerancia (max {_fmt_es(edge_desktop)} px escritorio / {_fmt_es(edge_mobile)} px movil, tolerancia 4/6) "
            f"y planos a {_fmt_num(flat_max)} (el suelo del rasterizador del kit sin candidato es {floor_text}). "
            "Ninguna excepcion convierte un FAIL numerico en PASS: el veredicto de producto se lee de los casos, "
            "con el exceso descompuesto en bandas y en elementos."
        ),
        "result_and_relays": (
            f"slice resultado de {masked('recipes', 1440, 'resultado')} px a 1440 en recipes "
            f"({masked('recipes', 1280, 'resultado')} px a 1280, {masked('recipes', 390, 'resultado')} px a 390) y de "
            f"{masked('simular', 1440, 'resultado')} px a 1440 en simular "
            f"({masked('simular', 1280, 'resultado')} px a 1280, {masked('simular', 390, 'resultado')} px a 390): "
            "la caja de resultado muestra el conteo servido y, solo con candidatas, la linea de destinos y limite mas las casillas de seleccion; "
            "en la captura pristine ambas vistas miden el estado vacio del prototipo y cualquier coste se mide en estos slices. "
            f"Slice relevos: {masked('recipes', 1440, 'relevos')} px a 1440 en recipes "
            f"({masked('recipes', 1280, 'relevos')} px a 1280, {masked('recipes', 390, 'relevos')} px a 390) y "
            f"{masked('simular', 1440, 'relevos')} px a 1440 en simular "
            f"({masked('simular', 1280, 'relevos')} px a 1280, {masked('simular', 390, 'relevos')} px a 390): "
            "la caja de relevos lista propuestas pendientes de otro actor (toma local HDB-328); sin relevos muestra el vacio honesto del prototipo."
        ),
        "form_texts": (
            f"slice operacion {masked('recipes', 1440, 'operacion')} px, ambito {masked('recipes', 1440, 'ambito')} px y boton "
            f"{masked('recipes', 1440, 'boton')} px a 1440 en recipes: el formulario conserva los textos del prototipo porque son ciertos "
            "tambien sobre el transporte servido (composicion declarativa, sin codigo arbitrario ni modelo); las opciones se construyen desde las reglas servidas."
        ),
    }


NOT_RUN = [
    "Lector de pantalla real y pintura en pixeles del anillo de foco (roles, estados ARIA, foco y teclado ejercitados por DOM en los recorridos).",
    "Navegador real de la persona fuera del Chromium headless del arnes (no se afirma Safari, Firefox ni el navegador instalado).",
    "Ejecucion de recetas en modo codigo: el servidor local no ofrece ejecutor aislado para la pagina; el SDK lo exige explicito (ISOLATED_EXECUTOR_UNAVAILABLE probado en el recorrido sdk-simular-dos-proyectos-sin-cambios) y ninguna ruta ejecuta codigo en el navegador ni en el proceso local (declarado, nunca PASS fingido).",
    "Transferencia de reserva de claim como operacion: no existe en el contrato servido (HDB-324: liberar + reservar por el nuevo actor desde Agentes); el relevo de esta pagina es la toma de la propuesta con su capsula de contexto (HDB-328).",
    "Recorridos en perfil hospedado (la pagina es superficie del perfil local; con HODEI_BOARDS_HOSTED_MODE=1 el binario local ni arranca y no hay cobertura hospedada ejecutable sobre el; la toma hospedada intransferible de HDB-328 no se ejercita aqui).",
    "Correccion independiente (primera evidencia de R9-21).",
]

RISKS = [
    "Las reglas de candidatas espejan reasons() del prototipo sobre campos servidos (dependencia no resuelta o ausente en el ambito, reserva activa de otro actor, pregunta sin respuesta): en el ambito de proyecto activo una dependencia de otro proyecto cuenta como ausente; en Todos los proyectos el corpus incluye todos los destinos legibles y un destino ilegible aporta cero candidatas (semantica de fetchRelationCorpus), declarado en el recorrido.",
    "Preparar minta una previsualizacion por proyecto destino solo con lo seleccionado; aplicar recorre los destinos en orden y corrobora cada recibo contra el persistido: un destino rechazado no revierte los ya aplicados (sin transaccion distribuida) y el aviso lo declara por recibo.",
    "El relevo lista solo propuestas pendientes o en conflicto del proyecto activo cuyo proponente registrado no es el actor actual; la toma local (HDB-328) re-enlaza el token conservando al proponente original en el sidecar y la hospedada sigue siendo intransferible por contrato, no redefinido aqui.",
    "El limite de operaciones espeja el presupuesto del SDK (50): por encima se previsualizan las primeras 50 por orden del corpus y la linea de destinos lo declara; el resto sigue disponible por SDK/CLI.",
    "El actor de las acciones es el actor local autodeclarado del perfil local, el mismo de la ficha y de Agentes; cambiarlo en el rail re-enlaza los relevos visibles sin conceder nada (el servidor revalida token, destino y revision en cada escritura).",
]


def default_binary() -> Path | None:
    return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
    proc = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "status", "--porcelain"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
    )
    raw = proc.stdout if proc.returncode == 0 else ""
    lines = [line for line in raw.splitlines() if "compat/evidence/hdb-332" not in line]
    return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary or default_binary()
    kit_root: Path = args.kit
    if not binary or not Path(binary).is_file():
        print("HDB332 BLOCKED: release binary not found (build it or pass --binary)")
        return 2
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB332 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
        return 2
    try:
        from playwright.sync_api import sync_playwright  # noqa: F401
    except Exception as exc:  # noqa: BLE001
        print(f"HDB332 BLOCKED: playwright unavailable: {exc}")
        return 2

    integrity_failures: list[str] = []
    out_dir: Path = args.out
    out_dir.mkdir(parents=True, exist_ok=True)
    work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb332-"))
    receipt: dict[str, Any] = {
        "tarea": "HDB-332",
        "alcance": "R9-21 recetas y relevos: pagina Recetas y relevos de Studio servida por Rust sobre la API local existente y los contratos de receta/continuidad ya entregados (sdk/recipe.ts HDB-260/HDB-259, relevos HDB-324, toma local HDB-328 con el proponente original preservado en el sidecar y la hospedada intransferible intacta), sin motor de recetas nuevo, sin tienda paralela ni ejecucion de codigo en el cliente; previsualizacion sin escrituras con seleccion, limites y vista previa por destino, propuestas por proyecto mediante el contrato de cambios compartido, aplicacion solo de lo seleccionado con recibos corroborados, cancelacion sin peticion, token ajeno/destino cambiado/revision movida sin efectos y relevos con capsula de contexto a otro actor",
        "metodo": {
            "regions": "recipes/simular content crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded)",
            "bands": "cabecera/formulario/resultado_relevos/resto cut at the form box and result box bottoms and the relays title top, at DOM landmarks measured on the locally rendered prototype",
            "pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
            "edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is RECIPES_EDGE_KEYS",
            "flats": "median RGB patches within +/-5 per channel at landmark-derived points",
            "journeys": "real mouse travel in Playwright over the workspace lab copy as Ilargia plus the SDK BoardsClient over its CLI transport: simulate a batch recipe in two projects (HOD+PK) with zero record writes and foreign-token/wrong-destination/cancelled/code-mode refusals, confirm only the PK part with reconciliation and an idempotent re-apply; preview in the GUI in Todos scope and active scope without writes, cancel a preparation (no request), prepare only the selected task, download the simulation, apply once with corroborated receipts and re-apply by API returning the same receipts without writes; mint a proposal as Ilargia and take it as Miren in Relevos with its context capsule (original proposer preserved); prove foreign-token, cross-project and moved-revision applies write nothing; re-read the applied task from disk, CLI and SDK; API negatives for empty preview and unknown tokens; record files backlog/**/*.md are the write oracle (proposal sidecars declared as server state)",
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
    alignment_run1: dict[str, Any] = {}
    alignment_run2: dict[str, Any] = {}
    dep_alignment_run1: dict[str, Any] = {}
    dep_alignment_run2: dict[str, Any] = {}
    try:
        visual_rows, manifest = load_visual(kit_root)
        kit_check = verify_references(kit_root, manifest)
        manifest_doc = {
            "visual_rows": len(visual_rows),
            "unique_references": len(manifest),
            "r9_21_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-21"),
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

        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(args=["--disable-gpu", "--disable-lcd-text"])
            proto = render_prototype(browser, kit_root, work_root)
            fresh_copy()
            server1 = WsServer(Path(binary), run_dir, work_root / "run1-server.log", "/api/workspace")
            if not server1.ready():
                integrity_failures.append("run1 server did not become ready")
            else:
                cli_run1 = compare_cli_to_seed(id_map["tasks"], Path(binary), run_dir, seed_data)
                if cli_run1["mismatches"]:
                    integrity_failures.append(f"run1 CLI/seed mismatches: {cli_run1['mismatches'][:4]}")
                alignment_run1 = _align_placeholders(hod_in_run())
                dep_alignment_run1 = _align_dependencies(run_dir, id_map, seed_data)
                run1_cases = capture_cases(browser, server1, kit_root, proto, runs_dir, "run1")
            server1.stop()
            fresh_copy()
            server2 = WsServer(Path(binary), run_dir, work_root / "run2-server.log", "/api/workspace")
            if not server2.ready():
                integrity_failures.append("run2 server did not become ready")
            else:
                cli_run2 = compare_cli_to_seed(id_map["tasks"], Path(binary), run_dir, seed_data)
                if cli_run2["mismatches"]:
                    integrity_failures.append(f"run2 CLI/seed mismatches: {cli_run2['mismatches'][:4]}")
                alignment_run2 = _align_placeholders(hod_in_run())
                dep_alignment_run2 = _align_dependencies(run_dir, id_map, seed_data)
                run2_cases = capture_cases(browser, server2, kit_root, proto, runs_dir, "run2")
                journeys, server2 = run_journeys(browser, server2, Path(binary), run_dir, id_map, work_root)
                negatives_api = api_negatives(server2, Path(binary), run_dir, id_map)
            server2.stop()
            browser.close()
            # Persist BOTH capture runs (HDB-330/331 lesson): run2 as
            # {state}-{width}.png (the persisted run cited by the
            # README) and run1 as {state}-{width}-run1.png.
            for case in run2_cases:
                src = Path(case["candidate"])
                if src.is_file():
                    shutil.copy2(src, out_dir / src.name)
            for case in run1_cases:
                src = Path(case["candidate"])
                if src.is_file():
                    shutil.copy2(src, out_dir / f"{src.stem}-run1{src.suffix}")
        receipt["seed"]["placeholder_alignment"] = {"run1": alignment_run1, "run2": alignment_run2}
        receipt["seed"]["dependency_alignment"] = {"run1": dep_alignment_run1, "run2": dep_alignment_run2}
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
        if not all(d["ok"] for d in determinism) or len(determinism) != len(STATES) * len(VIEWPORTS):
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
                                                  proto.get("same_rasterizer"), kit_root)
        receipt["not_run"] = NOT_RUN
        receipt["risks"] = RISKS
        product_pass = bool(
            counts_ok
            and run1_cases and all(c.get("verdict") == "REQUIERE_REVISION" for c in run1_cases)
            and run2_cases and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2_cases)
            and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
            and not journey_failures
            and tree_diff.get("ok", False)
        )
        receipt["verdict"] = "PASS" if product_pass else "FAIL"
        receipt["verdict_detail"] = (
            "recipes/simular regions within R9-21 tolerances and journeys pass"
            if product_pass else
            "recipes/simular region diverges from Studio or a journey failed; see visual cases, journeys, negatives_api, tree_diff and exceptions (excess decomposed in bands and element_slices)")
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
        print(f"HDB332 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
    print(f"HDB332 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
    print(f"HDB332 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
    print(f"HDB332 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
    if integrity_failures:
        return 1
    if args.strict_product and receipt.get("verdict") != "PASS":
        return 1
    return 0


def self_test() -> int:
    """Offline negatives: forged receipt, substituted reference, region drift, slices, frontmatter."""
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB332-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
        if not ok:
            failures.append(name)

    genuine = {"tarea": "HDB-332", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
    genuine["receipt_sha256"] = receipt_digest(genuine)
    ok_genuine, _ = verify_receipt_object(genuine)
    expect("genuine-receipt-verifies", ok_genuine)
    ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
    expect("forged-receipt-detected", not ok_forged, detail)
    with tempfile.TemporaryDirectory(prefix="hdb332-selftest-") as tmp:
        root = Path(tmp)
        rel = "referencia/pantallas/recipes-1440.png"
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
        record = root / "record.md"
        record.write_text(
            "---\nid: HOD-103\ntitle: Ajustar la navegación con teclado\nstatus: Pendiente\n"
            "dependencies:\n  - HOD-101\ndocumentation:\n  - doc-1\nreferences: []\nmilestone: Entrega verificable\n---\n\nBody\n",
            encoding="utf-8",
        )
        info = _record_info(root, "HOD-103") if False else None
        # _record_info searches backlog/ folders; exercise the frontmatter parser directly.
        fm = _frontmatter(record)
        expect("frontmatter-links-parse", fm.get("dependencies") == ["HOD-101"]
               and fm.get("documentation") == ["doc-1"] and fm.get("milestone") == "Entrega verificable"
               and info is None, str(fm))
    try:
        from PIL import Image
        import numpy as np

        with tempfile.TemporaryDirectory(prefix="hdb332-region-") as tmp:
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
            ok_same = region_compare332(ref_p, same_p, (0, 0, 400, 200), "recipes")
            ok_shift = region_compare332(ref_p, shifted_p, (0, 0, 400, 200), "recipes")
            expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
            expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
            sliced = base.copy()
            sliced[20:40, 20:60] = (255, 255, 255)
            sliced_p = Path(tmp) / "sliced.png"
            Image.fromarray(sliced).save(sliced_p)
            land = {
                "title": {"x": 20, "y": 20, "w": 40, "h": 20},
                "preview_btn": {"x": 300, "y": 20, "w": 40, "h": 20},
                "form_box": {"x": 20, "y": 20, "w": 360, "h": 20},
            }
            ok_sliced = region_compare332(ref_p, sliced_p, (0, 0, 400, 200), "recipes", None, land, land)
            slices = ok_sliced.get("element_slices") or {}
            groups = slices.get("groups") or {}
            expect("element-slices-title", groups.get("titulo", {}).get("pixels_over") == 800, str(groups.get("titulo", {}).get("pixels_over")))
            expect("element-slices-title-raw", groups.get("titulo", {}).get("pixels_over_raw") == 800, str(groups.get("titulo", {}).get("pixels_over_raw")))
            expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
                   f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
    except ImportError as exc:
        print(f"HDB332-SELFTEST region-comparator: BLOCKED {exc}")
        failures.append("region-comparator-blocked")
    if failures:
        print(f"HDB332-SELFTEST result: FAIL failures={','.join(failures)}")
        return 1
    print("HDB332-SELFTEST result: PASS")
    return 0


def verify_mode(receipt_path: Path) -> int:
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        print(f"HDB332-VERIFY FAIL: cannot read receipt: {exc}")
        return 1
    ok, detail = verify_receipt_object(receipt)
    print(f"HDB332-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
    if not ok:
        return 1
    manifest_path = receipt_path.parent / "reference-manifest.json"
    if manifest_path.is_file():
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        expected = receipt.get("kit", {}).get("unique_references")
        actual_count = manifest.get("unique_references")
        digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
        print(f"HDB332-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
        if actual_count != expected or not digest_ok:
            return 1
    print(f"HDB332-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="R9-21 recipes and relays harness and receipt (HDB-332).")
    parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
    parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB332_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
    parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-332")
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










