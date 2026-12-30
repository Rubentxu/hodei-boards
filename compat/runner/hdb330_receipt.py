#!/usr/bin/env python3
"""R9-16 drafts and archive harness and receipt (HDB-330).

Extends the R9 harness family (``hdb329_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the two delivered R9-16 surfaces — the
Borradores and Archivo Studio pages over the workspace lab copy,
built on the lifecycle contract HDB-239 already delivered
(``/api/drafts*``, ``/api/tasks/archived*``, ``/api/docs/archived*``,
``/api/decisions/archived*``, ``/api/milestones/archived*`` and the
cleanup preview/execute pair), with no new backend route and no
parallel store.

Journeys run real mouse travel as Ilargia: create a draft from
«Nuevo borrador» and promote it from its sheet; demote HOD-103 to
drafts and promote it back (fresh IDs, links compared on disk
before and after); archive and restore a task, a document, a
decision and a milestone (the last three archived from their own
Studio pages, restored from Archivo); cancel the cleanup
confirmation and prove nothing was archived, then confirm it and
restore one cleaned task; and refuse a restore whose destination
collides by ID, proving the page offers its exit, the archived
record stays put and nothing lands in another project. IDs and
links (dependencies, documentation, references) are compared from
the on-disk frontmatter oracle before and after every move.

Exit-code contract (no false successes), mirroring HDB-329:

- ``0`` — harness integrity holds (references verify, seed/CLI
  agrees, both capture runs agree, journeys executed, negatives
  detected). The product verdict lives in the receipt;
  ``--strict-product`` also exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them): both
states use the content crop ``x=[234,W)`` desktop / ``x=[0,W)``
mobile, ``y=[0,H)`` (rail R9-02 excluded), for the six R9-16 rows
of ``Visual.csv``/``Recorridos.csv``.

Capture determinism: both capture runs execute the pristine seed
at the same workdir path. The shared seed archives numbering
placeholders (``R9-01 placeholder N``) that the prototype seed
does not have; the harness removes those placeholder files from
the lab copy only (declared in ``seed.placeholder_alignment``)
before capturing, so the archive list shows exactly the seed's
archived record, HOD-115.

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

STATES = ["drafts", "archive"]
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
RAIL_WIDTH = 234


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


def bands_from_landmarks(state: str, landmarks: dict[str, Any], height: int) -> list[tuple[str, int, int]]:
	"""Diagnostic band rows cut at measured prototype landmark bottoms."""
	box_bottom = _rect_bottom(landmarks.get("box"), height - 200)
	if state == "archive":
		cleanup_bottom = _rect_bottom(landmarks.get("cleanup_btn"), box_bottom - 12)
		return [
			("limpieza", 0, cleanup_bottom),
			("archivo", cleanup_bottom, box_bottom),
			("resto", box_bottom, height),
		]
	return [
		("borradores", 0, box_bottom),
		("resto", box_bottom, height),
	]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	box = landmarks.get("box")
	if box:
		points["box_paper"] = (box["x"] + box["w"] - 30.0, box["y"] + 12.0)
	if state == "drafts":
		new_btn = landmarks.get("new_btn")
		if new_btn:
			points["new_btn_main"] = (new_btn["x"] + 8.0, new_btn["y"] + 8.0)
	else:
		badge = landmarks.get("badge")
		if badge:
			points["badge_bg"] = (badge["x"] + 3.0, badge["y"] + 3.0)
		cleanup = landmarks.get("cleanup_btn")
		if cleanup:
			points["cleanup_paper"] = (cleanup["x"] + 24.0, cleanup["y"] + cleanup["h"] - 8.0)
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

	Inner elements claim pixels before their outer box, so the
	masked attribution stays informative; raw counts are published
	alongside (see ``element_slice_counts``).
	"""
	if state == "archive":
		return [
			("titulo", _one(proto, "title"), _one(cand, "title")),
			("limpieza", _one(proto, "cleanup_btn"), _one(cand, "cleanup_btn")),
			("insignia", _one(proto, "badge"), _one(cand, "badge")),
			("restaurar", _one(proto, "restore_btn"), _one(cand, "restore_btn")),
			("tarjeta", _one(proto, "box"), _one(cand, "box")),
		]
	return [
		("titulo", _one(proto, "title"), _one(cand, "title")),
		("nuevo", _one(proto, "new_btn"), _one(cand, "new_btn")),
		("editar", _one(proto, "edit_btn"), _one(cand, "edit_btn")),
		("tarjeta", _one(proto, "box"), _one(cand, "box")),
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
			"la tarjeta exterior contiene a los grupos interiores, asi que los "
			"crudos se solapan y no suman contra el total de la region."),
		"remainder_note": (
			"El resto no atribuido a rects del prototipo es inferencia causal (desplazamientos "
			"en huecos entre rects, la cabecera compartida sobre el titulo y el topbar); el "
			"slicer solo mide los grupos."),
	}


def region_compare330(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str = "drafts",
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


DRAFTS_EDGE_KEYS = ("title", "new_btn", "box", "edit_btn")
ARCHIVE_EDGE_KEYS = ("title", "cleanup_btn", "box", "badge", "restore_btn")


def edge_compare330(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


PROTO_DRAFTS_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const main = document.querySelector('#mainContent') || document.body;
  const byText = (root, txt, sel='button') => root ? Array.from(root.querySelectorAll(sel)).find(e => (e.textContent || '').includes(txt)) || null : null;
  const box = Array.from(main.querySelectorAll('.box')).find(b => (b.textContent || '').includes('Editar borrador')) || null;
  return {
    title: rect(document.querySelector('#workspace h1') || main.querySelector('h1')),
    new_btn: rect(byText(document, 'Nuevo borrador')),
    box: rect(box),
    edit_btn: rect(box ? byText(box, 'Editar borrador') : null),
  };
}
"""

PROTO_ARCHIVE_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const main = document.querySelector('#mainContent') || document.body;
  const byText = (root, txt, sel='button') => root ? Array.from(root.querySelectorAll(sel)).find(e => (e.textContent || '').includes(txt)) || null : null;
  const box = Array.from(main.querySelectorAll('.box')).find(b => (b.textContent || '').includes('Restaurar')) || null;
  return {
    title: rect(document.querySelector('#workspace h1') || main.querySelector('h1')),
    cleanup_btn: rect(byText(main, 'Limpiar tareas terminadas')),
    box: rect(box),
    badge: rect(box ? box.querySelector('.badge') : null),
    restore_btn: rect(box ? byText(box, 'Restaurar') : null),
  };
}
"""

CAND_DRAFTS_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  return {
    title: rect(byId('studio-drafts-title')),
    new_btn: rect(byId('studio-drafts-new')),
    box: rect(byId('studio-drafts-item')),
    edit_btn: rect(byId('studio-drafts-edit')),
  };
}
"""

CAND_ARCHIVE_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  return {
    title: rect(byId('studio-archive-title')),
    cleanup_btn: rect(byId('studio-archive-cleanup')),
    box: rect(byId('studio-archive-item')),
    badge: rect(byId('studio-archive-badge')),
    restore_btn: rect(byId('studio-archive-restore')),
  };
}
"""


def _rail_open(page: Any, label: str) -> None:
    nav = page.locator("#rail button", has_text=label).first
    if not nav.is_visible():
        page.locator("#topbar button", has_text="Menú").first.click(timeout=10000)
        page.wait_for_timeout(500)
    nav.click(timeout=10000)


def _proto_open_drafts(page: Any) -> None:
    _rail_open(page, "Borradores")
    page.wait_for_selector("#mainContent .box button", timeout=10000)
    page.locator("#mainContent button", has_text="Editar borrador").first.wait_for(timeout=10000)
    page.wait_for_timeout(800)


def _proto_open_archive(page: Any) -> None:
    _rail_open(page, "Archivo")
    page.locator("#mainContent button", has_text="Limpiar tareas terminadas").first.wait_for(timeout=10000)
    page.locator("#mainContent button", has_text="Restaurar").first.wait_for(timeout=10000)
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
        "drafts": (_proto_open_drafts, PROTO_DRAFTS_LANDMARKS_JS),
        "archive": (_proto_open_archive, PROTO_ARCHIVE_LANDMARKS_JS),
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
        cmp_result = region_compare330(reference, shot, box, state)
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
    if state == "drafts":
        interactive = {"new_btn", "edit_btn"}
    else:
        interactive = {"cleanup_btn", "restore_btn"}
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
        if row.get("Caso") == "R9-16" and row.get("Estado") == state and int(row.get("Ancho") or 0) == width:
            return kit_root / row["Referencia"]
    return _reference_path(kit_root, state, width)


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
    """Capture the six Visual.csv R9-16 cases (drafts/archive x 3 sizes).

    Both states capture the pristine seed: one draft (HOD-114) and
    one archived task (HOD-115) after the declared placeholder
    alignment of the lab copy.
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
            if state == "drafts":
                page.goto(server.address + "/projects/hod/drafts")
                page.wait_for_selector('[data-testid="studio-drafts-item"]', timeout=30000)
            else:
                page.goto(server.address + "/projects/hod/archived")
                page.wait_for_selector('[data-testid="studio-archive-item"]', timeout=30000)
            page.wait_for_timeout(900)
            page.evaluate("document.fonts.ready")
            shot = outdir / f"{state}-{width}.png"
            page.screenshot(path=str(shot), animations="disabled")
            landmarks_js = CAND_DRAFTS_LANDMARKS_JS if state == "drafts" else CAND_ARCHIVE_LANDMARKS_JS
            cand_landmarks = page.evaluate(landmarks_js)
            proto_landmarks = proto["landmarks"][f"{state}-{width}"]
            bands = bands_from_landmarks(state, proto_landmarks, height)
            reference = _visual_reference(kit_root, state, width)
            box = region_box(state, width, height)
            pixels = region_compare330(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
            edge_keys = DRAFTS_EDGE_KEYS if state == "drafts" else ARCHIVE_EDGE_KEYS
            edges = edge_compare330(proto_landmarks, cand_landmarks, width, edge_keys)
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


def _tree_snapshot330(workspace_copy: Path) -> dict[str, str]:
    """SHA-256 of every file in a workspace copy, skipping lock/cache noise."""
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


def _changed_keys330(before: dict[str, str], after: dict[str, str]) -> list[str]:
    return sorted(k for k in set(before) | set(after) if before.get(k) != after.get(k))


def _slug330(title: str) -> str:
    import unicodedata

    decomposed = unicodedata.normalize("NFKD", title.lower())
    ascii_title = "".join(c for c in decomposed if not unicodedata.combining(c))
    return re.sub(r"[^a-z0-9]+", "-", ascii_title).strip("-")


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


def _find_record(hod_dir: Path, record_id: str, folders: tuple[str, ...]) -> Path | None:
    """Find a record file by frontmatter id under the given backlog folders."""
    for folder in folders:
        root = hod_dir / "backlog" / folder
        if not root.is_dir():
            continue
        for path in sorted(root.rglob("*.md")):
            if _frontmatter(path).get("id") == record_id:
                return path
    return None


def _links_of(path: Path | None) -> dict[str, Any]:
    if path is None:
        return {"found": False}
    fm = _frontmatter(path)
    return {
        "found": True,
        "path": path.as_posix(),
        "id": fm.get("id"),
        "title": fm.get("title"),
        "status": fm.get("status"),
        "dependencies": fm.get("dependencies") or [],
        "documentation": fm.get("documentation") or [],
        "references": fm.get("references") or [],
        "milestone": fm.get("milestone"),
        "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
    }


TASK_FOLDERS = ("tasks", "drafts", "archive/tasks", "archive/drafts", "completed")
DOC_FOLDERS = ("docs", "archive/docs")
DECISION_FOLDERS = ("decisions", "archive/decisions")


def _align_placeholders(hod_dir: Path) -> dict[str, Any]:
    """Remove seed numbering placeholders from the lab copy only.

    The shared seed archives ``R9-01 placeholder N`` tasks to reach
    the HOD-101 numbering; the prototype seed has no such records,
    so its archive list shows only HOD-115. The removal happens
    solely in this throwaway copy and is declared here.
    """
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


def _find_record_title(hod_dir: Path, title: str, folders: tuple[str, ...]) -> Path | None:
    for folder in folders:
        root = hod_dir / "backlog" / folder
        if not root.is_dir():
            continue
        for path in sorted(root.rglob("*.md")):
            if _frontmatter(path).get("title") == title:
                return path
    return None


def _archived_ids(server: WsServer, kind_path: str) -> list[str]:
    status, doc = _api_call(server, "GET", f"/projects/hod/api/{kind_path}")
    if status != 200 or not isinstance(doc, list):
        return []
    return [str(entry.get("id")) for entry in doc if isinstance(entry, dict) and entry.get("id")]


def run_journeys(browser: Any, server: WsServer, binary: Path, workspace_copy: Path,
                 id_map: dict[str, Any]) -> tuple[dict[str, Any], WsServer]:
    """Real browser journeys over Borradores and Archivo (HDB-330 / R9-16).

    Actor: Ilargia (prototype pair). Every move is contrasted with
    the on-disk frontmatter oracle (id, title, dependencies,
    documentation, references) before and after. The tree diff
    taken across the journeys proves every change stays inside the
    HOD project copy (moves between its backlog folders and its
    operational state); PK and ND stay byte-identical.
    """
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    pk_dir = workspace_copy / id_map["projects"]["PK"]["dir"]
    by_seed_key = {entry.get("seed_key"): entry.get("allocated_id") for entry in id_map["tasks"]}
    doc2_id = id_map["projects"]["HOD"]["docs"].get("5") or (by_seed_key.get("HOD-108") and "doc-2") or "doc-2"
    decision1_id = id_map["projects"]["HOD"]["decisions"].get("4") or "decision-1"
    results: dict[str, Any] = {}
    page_errors: list[str] = []
    context = browser.new_context(viewport={"width": 1280, "height": 720}, locale="es-ES",
                                  timezone_id="Europe/Madrid", color_scheme="light")
    context.add_init_script(
        "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
        "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
    )
    page = context.new_page()
    page.on("pageerror", lambda exc: page_errors.append(str(exc)))

    def goto_drafts() -> None:
        page.goto(server.address + "/projects/hod/drafts")
        page.wait_for_selector('[data-testid="studio-drafts-title"]', timeout=30000)
        page.wait_for_timeout(500)

    def goto_archive() -> None:
        page.goto(server.address + "/projects/hod/archived")
        page.wait_for_selector('[data-testid="studio-archive-title"]', timeout=30000)
        page.wait_for_timeout(500)

    def draft_texts() -> list[str]:
        locator = page.locator('[data-testid="studio-drafts-text"]')
        return [locator.nth(i).inner_text(timeout=10000).strip() for i in range(locator.count())]

    def open_draft_item(title: str) -> None:
        item = page.locator('[data-testid="studio-drafts-item"]', has_text=title).first
        item.locator('[data-testid="studio-drafts-edit"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=30000)
        page.wait_for_timeout(600)

    def open_task_sheet(task_id: str, title: str) -> None:
        page.goto(server.address + f"/projects/hod/board/{task_id}/{_slug330(title)}")
        page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=30000)
        page.wait_for_timeout(600)

    def wait_sheet_gone() -> None:
        page.wait_for_selector('[data-testid="studio-task-panel"]', state="detached", timeout=30000)
        page.wait_for_timeout(500)

    def archive_item(title: str) -> Any:
        return page.locator('[data-testid="studio-archive-item"]', has_text=title).first

    def restore_from_archive(title: str) -> None:
        item = archive_item(title)
        item.wait_for(timeout=10000)
        item.locator('[data-testid="studio-archive-restore"]').click(timeout=10000)
        page.wait_for_function(
            """(title) => ![...document.querySelectorAll('[data-testid="studio-archive-item"]')]
              .some(el => el.textContent.includes(title))""",
            arg=title, timeout=30000)
        page.wait_for_timeout(500)

    tree_before = _tree_snapshot330(workspace_copy)

    try:
        # J1: Nuevo borrador creates a draft; its sheet promotes it.
        try:
            goto_drafts()
            baseline = draft_texts()
            page.click('[data-testid="studio-drafts-new"]', timeout=10000)
            page.wait_for_selector('[data-testid="studio-task-title"]', timeout=30000)
            page.fill('[data-testid="studio-task-title"]', "Borrador temporal HDB-330")
            page.click('[data-testid="studio-task-save"]', timeout=10000)
            wait_sheet_gone()
            goto_drafts()
            texts = draft_texts()
            created_text = next((t for t in texts if "Borrador temporal HDB-330" in t), "")
            created_id = created_text.split(" · ")[0].strip() if created_text else ""
            seed_draft_id = by_seed_key.get("HOD-114") or "DRAFT-1"
            checks = {
                "baseline_only_seed_draft": baseline == [f"{seed_draft_id} · Explorar una cola por equipo"],
                "created_visible": bool(created_id),
            }
            promoted = None
            if created_id:
                open_draft_item("Borrador temporal HDB-330")
                toggle_text = page.locator('[data-testid="studio-task-draft-toggle"]').inner_text(timeout=10000)
                checks["sheet_offer_promote"] = "Promover" in toggle_text
                page.click('[data-testid="studio-task-draft-toggle"]', timeout=10000)
                wait_sheet_gone()
                goto_drafts()
                after_texts = draft_texts()
                promoted_path = _find_record_title(hod_dir, "Borrador temporal HDB-330", ("tasks",))
                promoted = _links_of(promoted_path)
                checks["promoted_gone_from_drafts"] = not any("Borrador temporal HDB-330" in t for t in after_texts)
                checks["promoted_task_on_board"] = bool(promoted.get("found"))
                checks["promoted_status_not_draft"] = promoted.get("status") not in (None, "Draft", "draft")
            results["nuevo_borrador_y_promover"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks, "draft_id": created_id, "promoted": promoted,
            }
        except Exception as exc:  # noqa: BLE001
            results["nuevo_borrador_y_promover"] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}

        # J2: demote HOD-103 to drafts, then promote it back.
        try:
            tid = by_seed_key.get("HOD-103") or "HOD-103"
            before_path = _find_record(hod_dir, tid, TASK_FOLDERS)
            before = _links_of(before_path)
            open_task_sheet(tid, str(before.get("title") or "Ajustar la navegación con teclado"))
            toggle_text = page.locator('[data-testid="studio-task-draft-toggle"]').inner_text(timeout=10000).strip()
            page.click('[data-testid="studio-task-draft-toggle"]', timeout=10000)
            page.wait_for_selector('[data-testid="task-demote-dialog"]', timeout=10000)
            page.click('[data-testid="task-demote-confirm"]', timeout=10000)
            # After a demotion the sheet reopens on the new draft
            # instead of closing; wait for that state, then leave
            # by navigation like a user going back to the list.
            page.wait_for_function(
                """() => { const el = document.querySelector('[data-testid="studio-task-panel"]');
                  return !el || (el.getAttribute('aria-label') || '').startsWith('DRAFT-'); }""",
                timeout=30000)
            page.wait_for_timeout(800)
            goto_drafts()
            title103 = str(before.get("title") or "")
            draft_text = next((t for t in draft_texts() if title103 in t), "")
            draft_id = draft_text.split(" · ")[0].strip() if draft_text else ""
            after_demote = _links_of(_find_record(hod_dir, draft_id, ("drafts",)) if draft_id else None)
            checks = {
                "sheet_offer_demote": "Pasar a borrador" in toggle_text,
                "draft_appears": bool(draft_id),
                "draft_fresh_id": bool(draft_id) and draft_id != tid,
                "draft_title_same": after_demote.get("title") == before.get("title"),
                "draft_deps_same": after_demote.get("dependencies") == before.get("dependencies"),
                "draft_docs_same": after_demote.get("documentation") == before.get("documentation"),
                "original_gone_from_tasks": _find_record(hod_dir, tid, ("tasks",)) is None,
            }
            promoted = None
            promoted_id = ""
            if draft_id:
                open_draft_item(title103)
                page.click('[data-testid="studio-task-draft-toggle"]', timeout=10000)
                wait_sheet_gone()
                promoted_path = _find_record_title(hod_dir, title103, ("tasks",))
                promoted = _links_of(promoted_path)
                promoted_id = str(promoted.get("id") or "")
                goto_drafts()
                checks["promoted_back_on_board"] = bool(promoted.get("found"))
                checks["promoted_fresh_id"] = bool(promoted_id) and promoted_id not in (tid, draft_id)
                checks["promoted_deps_same"] = promoted.get("dependencies") == before.get("dependencies")
                checks["promoted_docs_same"] = promoted.get("documentation") == before.get("documentation")
                checks["promoted_title_same"] = promoted.get("title") == before.get("title")
                checks["draft_gone_after_promote"] = not any(title103 in t for t in draft_texts())
            results["degradar_y_promover_hod103"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks, "before": before, "after_demote": after_demote,
                "draft_id": draft_id, "promoted": promoted, "promoted_id": promoted_id,
            }
        except Exception as exc:  # noqa: BLE001
            results["degradar_y_promover_hod103"] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}

        # J3: archive HOD-105 from its sheet and restore it from Archivo.
        try:
            tid = by_seed_key.get("HOD-105") or "HOD-105"
            before = _links_of(_find_record(hod_dir, tid, TASK_FOLDERS))
            title105 = str(before.get("title") or "")
            open_task_sheet(tid, title105)
            page.click('[data-testid="studio-task-archive"]', timeout=10000)
            page.wait_for_selector('[data-testid="task-archive-dialog"]', timeout=10000)
            page.click('[data-testid="task-archive-confirm"]', timeout=10000)
            wait_sheet_gone()
            goto_archive()
            badge_text = archive_item(title105).locator('[data-testid="studio-archive-badge"]').inner_text(timeout=10000).strip()
            in_archive = _find_record(hod_dir, tid, ("archive/tasks",)) is not None
            restore_from_archive(title105)
            notice_text = page.locator('[data-testid="studio-archive-notice"]').inner_text(timeout=10000)
            after = _links_of(_find_record(hod_dir, tid, ("tasks",)))
            checks = {
                "badge_is_task_id": badge_text == tid,
                "archived_on_disk": in_archive,
                "restore_notice": "Registro restaurado" in notice_text,
                "back_on_board_same_id": after.get("id") == tid,
                "title_same": after.get("title") == before.get("title"),
                "deps_same": after.get("dependencies") == before.get("dependencies"),
                "docs_same": after.get("documentation") == before.get("documentation"),
                "refs_same": after.get("references") == before.get("references"),
            }
            results["archivar_restaurar_tarea_hod105"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks, "before": before, "after": after, "notice": notice_text.strip()[:200],
            }
        except Exception as exc:  # noqa: BLE001
            results["archivar_restaurar_tarea_hod105"] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}
        # J4: archive doc-2 from Documentación and restore it from Archivo.
        try:
            before = _links_of(_find_record(hod_dir, doc2_id, DOC_FOLDERS))
            title_doc = str(before.get("title") or "Protocolo de relevo entre agentes")
            page.goto(server.address + "/projects/hod/documentation")
            page.wait_for_selector('[data-testid="studio-docs-doc"]', timeout=30000)
            page.wait_for_timeout(500)
            page.locator('[data-testid="studio-docs-doc"]', has_text=title_doc).first.click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-docs-archive"]', timeout=30000)
            page.wait_for_timeout(400)
            page.click('[data-testid="studio-docs-archive"]', timeout=10000)
            page.wait_for_timeout(1200)
            goto_archive()
            badge_text = archive_item(title_doc).locator('[data-testid="studio-archive-badge"]').inner_text(timeout=10000).strip()
            in_archive = _find_record(hod_dir, doc2_id, ("archive/docs",)) is not None
            restore_from_archive(title_doc)
            after = _links_of(_find_record(hod_dir, doc2_id, ("docs",)))
            task108 = _links_of(_find_record(hod_dir, by_seed_key.get("HOD-108") or "HOD-108", TASK_FOLDERS))
            checks = {
                "badge_is_doc_id": badge_text == doc2_id,
                "archived_on_disk": in_archive,
                "back_same_id": after.get("id") == doc2_id,
                "title_same": after.get("title") == before.get("title"),
                "task_link_kept": doc2_id in (task108.get("documentation") or []),
            }
            results["archivar_restaurar_documento"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks, "before": before, "after": after, "doc_id": doc2_id,
            }
        except Exception as exc:  # noqa: BLE001
            results["archivar_restaurar_documento"] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}

        # J5: archive decision-1 from Decisiones and restore it from Archivo.
        try:
            before = _links_of(_find_record(hod_dir, decision1_id, DECISION_FOLDERS))
            title_dec = str(before.get("title") or "Conservar Markdown como fuente de verdad")
            page.goto(server.address + "/projects/hod/decisions")
            page.wait_for_selector('[data-testid="studio-adr-decision"]', timeout=30000)
            page.wait_for_timeout(500)
            page.locator('[data-testid="studio-adr-decision"]', has_text=title_dec).first.click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-adr-archive"]', timeout=30000)
            page.wait_for_timeout(400)
            page.click('[data-testid="studio-adr-archive"]', timeout=10000)
            page.wait_for_timeout(1200)
            goto_archive()
            badge_text = archive_item(title_dec).locator('[data-testid="studio-archive-badge"]').inner_text(timeout=10000).strip()
            in_archive = _find_record(hod_dir, decision1_id, ("archive/decisions",)) is not None
            restore_from_archive(title_dec)
            after = _links_of(_find_record(hod_dir, decision1_id, ("decisions",)))
            task101 = _links_of(_find_record(hod_dir, by_seed_key.get("HOD-101") or "HOD-101", TASK_FOLDERS))
            checks = {
                "badge_is_decision_id": badge_text == decision1_id,
                "archived_on_disk": in_archive,
                "back_same_id": after.get("id") == decision1_id,
                "title_same": after.get("title") == before.get("title"),
                "task_link_kept": decision1_id in (task101.get("documentation") or []),
            }
            results["archivar_restaurar_decision"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks, "before": before, "after": after, "decision_id": decision1_id,
            }
        except Exception as exc:  # noqa: BLE001
            results["archivar_restaurar_decision"] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}

        # J6: archive a journey milestone from Planificación, restore from Archivo.
        try:
            code, out = _run_cli(Path(binary), hod_dir, ["milestone", "add", "Hito temporal HDB-330"])
            ms_path = _find_record_title(hod_dir, "Hito temporal HDB-330", ("milestones",))
            before = _links_of(ms_path)
            ms_id = str(before.get("id") or "")
            page.goto(server.address + "/projects/hod/milestones")
            page.wait_for_selector('[data-testid="studio-plan-milestone-archive"]', timeout=30000)
            page.wait_for_timeout(600)
            buttons = page.locator('[data-testid="studio-plan-milestone-archive"]')
            picked = buttons.first.evaluate(
                """(first) => {
                  const btns = [...document.querySelectorAll('[data-testid="studio-plan-milestone-archive"]')];
                  return btns.findIndex((btn) => {
                    let node = btn;
                    while (node) {
                      if ((node.textContent || '').includes('Hito temporal HDB-330')
                          && node.querySelectorAll('[data-testid="studio-plan-milestone-archive"]').length === 1) return true;
                      node = node.parentElement;
                    }
                    return false;
                  });
                }""")
            if picked < 0:
                raise RuntimeError("milestone archive button not located")
            buttons.nth(picked).click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-plan-archive-confirm-dialog"]', timeout=10000)
            page.click('[data-testid="studio-plan-archive-confirm-confirm"]', timeout=10000)
            page.wait_for_timeout(1200)
            goto_archive()
            badge_text = archive_item("Hito temporal HDB-330").locator('[data-testid="studio-archive-badge"]').inner_text(timeout=10000).strip()
            in_archive = _find_record_title(hod_dir, "Hito temporal HDB-330", ("archive/milestones",)) is not None
            restore_from_archive("Hito temporal HDB-330")
            after = _links_of(_find_record_title(hod_dir, "Hito temporal HDB-330", ("milestones",)))
            checks = {
                "cli_create_ok": code == 0 and bool(ms_id),
                "badge_is_hito": badge_text == "Hito",
                "archived_on_disk": in_archive,
                "back_same_id": after.get("id") == ms_id and bool(ms_id),
                "title_same": after.get("title") == before.get("title"),
            }
            results["archivar_restaurar_hito"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks, "before": before, "after": after, "milestone_id": ms_id,
                "cli_out": out.strip()[:200],
            }
        except Exception as exc:  # noqa: BLE001
            results["archivar_restaurar_hito"] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}

        # J7: cancelling the cleanup confirmation archives nothing.
        try:
            _st, preview = _api_call(server, "GET", "/projects/hod/api/tasks/cleanup?age=0")
            candidate_ids = [str(t.get("id")) for t in (preview.get("tasks") or [])]
            candidate_shas = {
                cid: str((_links_of(_find_record(hod_dir, cid, ("tasks",)))).get("sha256") or "")
                for cid in candidate_ids
            }
            archived_before = _archived_ids(server, "tasks/archived")
            goto_archive()
            page.click('[data-testid="studio-archive-cleanup"]', timeout=10000)
            page.wait_for_selector('[data-testid="studio-archive-cleanup-panel"]', timeout=10000)
            panel_text = page.locator('[data-testid="studio-archive-cleanup-panel"]').inner_text(timeout=10000)
            page.click('[data-testid="studio-archive-cleanup-cancel"]', timeout=10000)
            page.wait_for_selector('[data-testid="studio-archive-cleanup-panel"]', state="detached", timeout=10000)
            archived_after = _archived_ids(server, "tasks/archived")
            candidate_still_active = all(
                _find_record(hod_dir, cid, ("tasks",)) is not None
                and str((_links_of(_find_record(hod_dir, cid, ("tasks",)))).get("sha256") or "") == candidate_shas[cid]
                for cid in candidate_ids
            )
            checks = {
                "preview_nonempty": bool(candidate_ids),
                "panel_lists_candidates": all(cid in panel_text for cid in candidate_ids),
                "panel_closed_on_cancel": page.locator('[data-testid="studio-archive-cleanup-panel"]').count() == 0,
                "archived_unchanged": archived_after == archived_before,
                "candidates_untouched": candidate_still_active,
            }
            results["limpieza_cancelada_no_borra"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks, "candidate_ids": candidate_ids,
                "archived_before": archived_before, "archived_after": archived_after,
            }
        except Exception as exc:  # noqa: BLE001
            results["limpieza_cancelada_no_borra"] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}

        # J8: confirming the cleanup archives exactly the preview; restore one.
        try:
            goto_archive()
            page.click('[data-testid="studio-archive-cleanup"]', timeout=10000)
            page.wait_for_selector('[data-testid="studio-archive-cleanup-panel"]', timeout=10000)
            panel_text = page.locator('[data-testid="studio-archive-cleanup-panel"]').inner_text(timeout=10000)
            page.click('[data-testid="studio-archive-cleanup-confirm"]', timeout=10000)
            page.wait_for_selector('[data-testid="studio-archive-cleanup-panel"]', state="detached", timeout=30000)
            page.wait_for_timeout(800)
            notice_text = page.locator('[data-testid="studio-archive-notice"]').inner_text(timeout=10000)
            archived_now = _archived_ids(server, "tasks/archived")
            first_id = next((cid for cid in candidate_ids if cid in archived_now), "")
            first_title = str((_links_of(_find_record(hod_dir, first_id, ("archive/tasks",)))).get("title") or "") if first_id else ""
            checks = {
                "panel_listed_candidates": all(cid in panel_text for cid in candidate_ids),
                "all_candidates_archived": bool(candidate_ids) and all(cid in archived_now for cid in candidate_ids),
                "notice_visible": bool(notice_text.strip()),
            }
            if first_title:
                restore_from_archive(first_title)
                checks["one_restored_from_archive"] = first_id not in _archived_ids(server, "tasks/archived") \
                    and _find_record(hod_dir, first_id, ("tasks",)) is not None
            results["limpieza_confirmada_archiva"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks, "candidate_ids": candidate_ids, "archived_now": archived_now,
                "notice": notice_text.strip()[:260], "restored_id": first_id,
            }
        except Exception as exc:  # noqa: BLE001
            results["limpieza_confirmada_archiva"] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}

        # J9: ID collision on restore offers the exit and restores nowhere else.
        try:
            tid115 = by_seed_key.get("HOD-115") or "HOD-115"
            archived_path = _find_record(hod_dir, tid115, ("archive/tasks",))
            title115 = str((_links_of(archived_path)).get("title") or "Importar la versión antigua")
            planted_path = None
            planted_sha = ""
            archived_sha = ""
            pk_has_planted = False
            if archived_path is not None:
                archived_sha = hashlib.sha256(archived_path.read_bytes()).hexdigest()
                planted_path = hod_dir / "backlog" / "tasks" / archived_path.name
                planted_path.write_bytes(archived_path.read_bytes())
                planted_sha = hashlib.sha256(planted_path.read_bytes()).hexdigest()
                pk_has_planted = any(
                    pk_dir.joinpath(*rel, archived_path.name).is_file()
                    for rel in (("backlog", "tasks"), ("backlog", "archive", "tasks"))
                )
            goto_archive()
            restore_btn = archive_item(title115).locator('[data-testid="studio-archive-restore"]')
            restore_btn.click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-archive-notice"]', timeout=10000)
            notice_text = page.locator('[data-testid="studio-archive-notice"]').inner_text(timeout=10000)
            page.click('[data-testid="studio-archive-notice-close"]', timeout=10000)
            page.wait_for_selector('[data-testid="studio-archive-notice"]', state="detached", timeout=10000)
            row_stays = archive_item(title115).count() == 1
            planted_intact = (
                planted_path is not None and planted_path.is_file()
                and hashlib.sha256(planted_path.read_bytes()).hexdigest() == planted_sha
            )
            archived_intact = (
                archived_path is not None and archived_path.is_file()
                and hashlib.sha256(archived_path.read_bytes()).hexdigest() == archived_sha
            )
            pk_clean_after = not any(
                pk_dir.joinpath(*rel, archived_path.name).is_file()  # type: ignore[union-attr]
                for rel in (("backlog", "tasks"), ("backlog", "archive", "tasks"))
            ) if archived_path is not None else False
            checks = {
                "planted_collision": planted_path is not None,
                "refusal_notice_shown": any(
                    phrase in notice_text
                    for phrase in ("cannot be restored", "already has a file", "is ambiguous")),
                "exit_dismisses_notice": page.locator('[data-testid="studio-archive-notice"]').count() == 0,
                "row_stays_in_archive": row_stays,
                "archived_file_intact": archived_intact,
                "planted_file_intact": planted_intact,
                "nothing_in_other_project": pk_clean_after and not pk_has_planted,
            }
            restored = None
            if planted_path is not None:
                planted_path.unlink()
                restore_from_archive(title115)
                restored = _links_of(_find_record(hod_dir, tid115, ("tasks",)))
                checks["restores_once_collision_cleared"] = restored.get("id") == tid115
            results["colision_id_no_restaura"] = {
                "result": "PASS" if all(checks.values()) else "FAIL",
                "checks": checks, "notice": notice_text.strip()[:320],
                "task_id": tid115, "restored": restored,
            }
        except Exception as exc:  # noqa: BLE001
            results["colision_id_no_restaura"] = {"result": "FAIL", "error": f"{type(exc).__name__}: {exc}"}
    finally:
        tree_after = _tree_snapshot330(workspace_copy)
        changed = _changed_keys330(tree_before, tree_after)

        def _allowed(rel: str) -> bool:
            return rel.startswith("project-hod/")

        unexpected = [rel for rel in changed if not _allowed(rel)]
        results["_tree_diff"] = {
            "changed": changed, "unexpected": unexpected, "ok": not unexpected,
            "note": "every journey write stays inside the HOD lab copy (moves between its backlog folders and its operational state); PK and ND copies are byte-identical",
        }
        results["_page_errors"] = page_errors
        context.close()
    return results, server


def api_negatives(server: WsServer, binary: Path, workspace_copy: Path,
                  id_map: dict[str, Any]) -> dict[str, Any]:
    """Independent API negatives for the lifecycle surface (HDB-330).

    None of them may move or rewrite the targeted record: the
    HOD-105 task file hash is compared before and after.
    """
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    by_seed_key = {entry.get("seed_key"): entry.get("allocated_id") for entry in id_map["tasks"]}
    checks: dict[str, bool] = {}
    evidence: dict[str, Any] = {}
    try:
        tid105 = by_seed_key.get("HOD-105") or "HOD-105"
        file105 = _find_record(hod_dir, tid105, ("tasks",))
        sha_before = _links_of(file105).get("sha256")

        st, doc = _api_call(server, "POST", "/projects/hod/api/drafts/HOD-999/promote")
        evidence["promote_missing_draft"] = {"status": st, "body": str(doc)[:200]}
        checks["promote_missing_draft_404"] = st == 404

        st, doc = _api_call(server, "POST", f"/projects/hod/api/tasks/{tid105}/restore")
        evidence["restore_active_task"] = {"status": st, "body": str(doc)[:200]}
        checks["restore_active_task_400"] = st == 400

        st, doc = _api_call(server, "POST", "/projects/hod/api/tasks/HOD-999/archive")
        evidence["archive_missing_task"] = {"status": st, "body": str(doc)[:200]}
        checks["archive_missing_task_404"] = st == 404

        st, doc = _api_call(server, "POST", "/projects/hod/api/tasks/cleanup/execute", {})
        evidence["cleanup_execute_empty"] = {"status": st, "body": str(doc)[:200]}
        checks["cleanup_execute_empty_400"] = st == 400

        st, doc = _api_call(server, "GET", "/projects/hod/api/tasks/cleanup")
        evidence["cleanup_preview_no_age"] = {"status": st, "body": str(doc)[:200]}
        checks["cleanup_preview_no_age_400"] = st == 400

        st, doc = _api_call(server, "POST", "/projects/hod/api/docs/doc-999/restore")
        evidence["restore_missing_doc"] = {"status": st, "body": str(doc)[:200]}
        checks["restore_missing_doc_404"] = st == 404

        sha_after = _links_of(_find_record(hod_dir, tid105, ("tasks",))).get("sha256")
        checks["task_file_untouched"] = sha_after == sha_before and sha_before is not None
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
    """Bounded exceptions computed FROM the run1 cases (HDB-330).

    Every count cited here is read out of the run1 cases of this
    same receipt (percentages, bands, masked and raw element
    slices, remainders); no figure is hard-coded in the runner, so
    the exceptions, the slices and the archived captures cannot
    drift apart. No exception converts a numeric FAIL into PASS.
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

    floor_values = [float(v["pct_over_threshold"]) for v in (same_rasterizer or {}).values()
                    if v.get("pct_over_threshold") is not None]
    floor_text = (f"{_fmt_es(min(floor_values))}-{_fmt_es(max(floor_values))} %"
                  if floor_values else "sin suelo medido")
    edge_desktop = max(float(case(s, w)["edge_max_delta"]) for s in STATES for w in (1440, 1280))
    edge_mobile = max(float(case(s, 390)["edge_max_delta"]) for s in STATES)
    flat_max = max(float(c["flat_max_delta"]) for c in run1_cases)

    def band(state: str, width: int, name: str) -> int:
        return int(case(state, width)["bands"][name]["pixels_over"])

    return [
        (
            "Regiones entregadas (AC5): borradores y archivo en recorte de contenido x=[234,W) escritorio / x=[0,W) movil, y=[0,H), para las seis filas R9-16 (Visual.csv y Recorridos.csv); el rail (R9-02) queda fuera y el topbar compartido entra en el recorte, con su residuo en el resto medido "
            f"({remainder('drafts', 390)} px en borradores movil, {remainder('archive', 1440)} px en archivo a 1440). "
            f"Bordes en tolerancia (max {_fmt_es(edge_desktop)} px escritorio / {_fmt_es(edge_mobile)} px movil, tolerancia 4/6) y planos a {_fmt_num(flat_max)} "
            f"(el suelo del rasterizador del kit sin candidato es {floor_text}, asi que el exceso numerico restante no es suelo de rasterizacion). "
            "Ninguna excepcion convierte un FAIL numerico en PASS: el veredicto de producto se lee de los casos, con el exceso descompuesto por bandas y por elemento."
        ),
        (
            "Borradores (descomposicion de run1): "
            f"{case('drafts', 1440)['pct_over_threshold']} % a 1440 ({case('drafts', 1440)['pixels_over']} px), {case('drafts', 1280)['pct_over_threshold']} % a 1280 ({case('drafts', 1280)['pixels_over']} px) y {case('drafts', 390)['pct_over_threshold']} % a 390 ({case('drafts', 390)['pixels_over']} px), "
            f"con tarjeta enmascarada de {masked('drafts', 1440, 'tarjeta')} px a 1440 (cruda {raw('drafts', 1440, 'tarjeta')} px), titulo {masked('drafts', 1440, 'titulo')} px, nuevo {masked('drafts', 1440, 'nuevo')} px y editar {masked('drafts', 1440, 'editar')} px (crudo {raw('drafts', 1440, 'editar')} px); "
            f"bandas: cabecera {band('drafts', 1440, 'borradores')} px y resto {band('drafts', 1440, 'resto')} px a 1440. "
            "La pagina solo lee /api/drafts y abre la ficha en modo borrador; sin tienda paralela ni texto de demostracion. La ID servida del borrador de la semilla es la asignada por el almacen de borradores (DRAFT-n), no la clave de semilla HOD-114 del prototipo (que nombra el registro sin asignarle una tarea): la diferencia de glifos de esa ID y el desplazamiento del texto que sigue viven en el slice tarjeta medido arriba, y Rust conserva la autoridad de la ID asignada."
        ),
        (
            "Archivo (descomposicion de run1): "
            f"{case('archive', 1440)['pct_over_threshold']} % a 1440 ({case('archive', 1440)['pixels_over']} px), {case('archive', 1280)['pct_over_threshold']} % a 1280 ({case('archive', 1280)['pixels_over']} px) y {case('archive', 390)['pct_over_threshold']} % a 390 ({case('archive', 390)['pixels_over']} px), "
            f"con tarjeta enmascarada de {masked('archive', 1440, 'tarjeta')} px a 1440 (cruda {raw('archive', 1440, 'tarjeta')} px), limpieza {masked('archive', 1440, 'limpieza')} px, insignia {masked('archive', 1440, 'insignia')} px y restaurar {masked('archive', 1440, 'restaurar')} px (crudo {raw('archive', 1440, 'restaurar')} px); "
            f"bandas a 1440: limpieza {band('archive', 1440, 'limpieza')} px, archivo {band('archive', 1440, 'archivo')} px y resto {band('archive', 1440, 'resto')} px. "
            "El listado es por tipo (tareas, documentos, decisiones e hitos) con la accion Restaurar visible en cada fila; la limpieza solo archiva tras la confirmacion de la vista previa."
        ),
        (
            "Ciclo de vida (mecanica, no superficie): promover asigna un ID de tarea nuevo y degradar libera el ID de tarea a cambio de un ID de borrador nuevo (politica de HDB-239 medida en los recorridos); "
            "los vinculos salientes del registro movido (dependencias, documentacion y referencias) se comparan antes y despues desde el frontmatter en disco, y los entrantes hacia la ID liberada se limpian en los registros que la nombran. "
            "Restaurar con el destino ocupado (colision de ID/nombre) es rechazado por el servidor: la pagina muestra el mensaje con salida (Cerrar) y el registro permanece archivado, sin restaurarlo en otro proyecto."
        ),
    ]


NOT_RUN = [
    {
        "item": "Lector de pantalla real",
        "cause": "Sin lector de pantalla en el arnes; roles status/alert, aria-label de restaurar/editar y foco se ejercitan por DOM en los recorridos.",
    },
    {
        "item": "Pintura del anillo de foco en pixeles",
        "cause": "El foco se aserta por DOM; el anillo :focus-visible no se aserta en pixeles en ninguna region.",
    },
    {
        "item": "Navegador real de usuario fuera de Chromium",
        "cause": "Los recorridos y capturas corren en Chromium headless de Playwright (el mismo rasterizador con el que el suelo kit-vs-local mide 0 en las referencias); no se afirma Safari ni Firefox ni el navegador instalado de la persona.",
    },
    {
        "item": "Recorridos en perfil hospedado",
        "cause": "Las paginas son del perfil local sobre la API local existente; con HODEI_BOARDS_HOSTED_MODE=1 el binario local ni arranca (fail-closed en el arranque), asi que no hay recorrido de navegador hospedado ejecutable sobre el binario y no se afirma cobertura hospedada de esta superficie.",
    },
    {
        "item": "Correccion independiente del cotejo",
        "cause": "Esta es la primera evidencia de R9-16.",
    },
]

RISKS = [
    "Promover asigna un ID de tarea nuevo al borrador y degradar libera el ID de tarea asignando un ID de borrador nuevo (politica HDB-239): los enlaces entrantes a la ID liberada se limpian en los registros que la nombran, asi que la comparacion antes/despues cubre los vinculos del registro movido y declara la liberacion en lugar de fingir identidad continua.",
    "El boton «Limpiar tareas terminadas» de la pagina Studio usa la vista previa de edad 0 (todas las tareas en estado terminal activas): la confirmacion lista exactamente esas y solo archiva tras confirmar; cancelar no archiva nada (medido por SHA y por el listado de archivados). El selector de edad por antiguedad sigue existiendo en la limpieza de la navegacion clasica.",
    "Restaurar es rechazado cuando el destino ya existe (colision de ID/nombre de fichero): la pagina muestra el mensaje del servidor con salida por «Cerrar» y el registro permanece archivado; nunca se restaura en otro proyecto ni con otro ID (medido en el recorrido de colision).",
    "El archivo lista por tipo en el orden tareas, documentos, decisiones e hitos; los hitos muestran la insignia «Hito» (la lista servida no expone un ID numerico de hito comparable al de tareas/docs/decisiones) y restaurar un hito no reasigna por si solo las tareas que lo referenciaban si fueron movidas mientras tanto, comportamiento medido en el ciclo de vida existente.",
    "El actor de las acciones es el actor local autodeclarado del perfil local (clave hodei-local-actor), el mismo de la ficha y de las demas paginas Studio locales.",
]


def default_binary() -> Path | None:
    return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
    proc = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "status", "--porcelain"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
    )
    raw = proc.stdout if proc.returncode == 0 else ""
    lines = [line for line in raw.splitlines() if "compat/evidence/hdb-330" not in line]
    return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary or default_binary()
    kit_root: Path = args.kit
    if not binary or not Path(binary).is_file():
        print("HDB330 BLOCKED: release binary not found (build it or pass --binary)")
        return 2
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB330 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
        return 2
    try:
        from playwright.sync_api import sync_playwright  # noqa: F401
    except Exception as exc:  # noqa: BLE001
        print(f"HDB330 BLOCKED: playwright unavailable: {exc}")
        return 2

    integrity_failures: list[str] = []
    out_dir: Path = args.out
    out_dir.mkdir(parents=True, exist_ok=True)
    work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb330-"))
    receipt: dict[str, Any] = {
        "tarea": "HDB-330",
        "alcance": "R9-16 borradores y archivo: paginas Studio Borradores y Archivo servidas por Rust sobre el ciclo de vida local existente (HDB-239: /api/drafts con promocion, /api/tasks/archived, /api/docs/archived, /api/decisions/archived y /api/milestones/archived con restauracion por tipo, y la limpieza de tareas terminadas con vista previa y confirmacion explicita), sin ruta nueva ni tienda paralela; promover y degradar se ejercitan desde la ficha (HDB-314/HDB-322) comparando IDs y vinculos en disco antes y despues, cancelar la limpieza no archiva nada y una colision de ID al restaurar se rechaza con salida en la pagina sin restaurar en otro proyecto",
        "metodo": {
            "regions": "drafts/archive content crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded)",
            "bands": "drafts: borradores/resto cut at the first box bottom; archive: limpieza/archivo/resto cut at the cleanup button and first box bottoms, at DOM landmarks measured on the locally rendered prototype",
            "pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
            "edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is DRAFTS_EDGE_KEYS / ARCHIVE_EDGE_KEYS only",
            "flats": "median RGB patches within +/-5 per channel at landmark-derived points",
            "journeys": "real mouse travel in Playwright over the workspace lab copy as Ilargia: create a draft from Nuevo borrador and promote it from its sheet (fresh task id on the board); demote HOD-103 via Pasar a borrador plus confirmation (fresh draft id, original task released) and promote it back, comparing dependencies/documentation/references from on-disk frontmatter before and after each move; archive HOD-105 from its task sheet and restore it from Archivo (same id and links); archive doc-2 from Documentacion and decision-1 from Decisiones and restore both from Archivo (same ids, task links kept); create a journey milestone by CLI, archive it from Planificacion with confirmation and restore it from Archivo (badge Hito, same id); open the cleanup preview (age 0) and cancel it proving candidates byte-identical and the archived list unchanged, then confirm it proving exactly the previewed tasks archived and restore one; plant an ID collision for archived HOD-115 (same file name on the board) and prove Restaurar is refused with the server message and a Cerrar exit, the archived and planted files stay intact, nothing lands in the PK copy, and restoring succeeds once the collision is cleared; API negatives for promote/restore/archive/cleanup; the tree diff proves every write stays inside the HOD lab copy",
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
    try:
        visual_rows, manifest = load_visual(kit_root)
        kit_check = verify_references(kit_root, manifest)
        manifest_doc = {
            "visual_rows": len(visual_rows),
            "unique_references": len(manifest),
            "r9_16_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-16"),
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
                run2_cases = capture_cases(browser, server2, kit_root, proto, runs_dir, "run2")
                journeys, server2 = run_journeys(browser, server2, Path(binary), run_dir, id_map)
                negatives_api = api_negatives(server2, Path(binary), run_dir, id_map)
            server2.stop()
            browser.close()
            for case in run2_cases:
                src = Path(case["candidate"])
                if src.is_file():
                    shutil.copy2(src, out_dir / src.name)
        receipt["seed"]["placeholder_alignment"] = {"run1": alignment_run1, "run2": alignment_run2}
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
            "drafts/archive regions within R9-16 tolerances and journeys pass"
            if product_pass else
            "drafts/archive region diverges from Studio or a journey failed; see visual cases, journeys, negatives_api, tree_diff and exceptions (excess decomposed in bands and element_slices)")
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
        print(f"HDB330 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
    print(f"HDB330 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
    print(f"HDB330 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
    print(f"HDB330 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
    if integrity_failures:
        return 1
    if args.strict_product and receipt.get("verdict") != "PASS":
        return 1
    return 0


def self_test() -> int:
    """Offline negatives: forged receipt, substituted reference, region drift, slices, frontmatter."""
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB330-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
        if not ok:
            failures.append(name)

    genuine = {"tarea": "HDB-330", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
    genuine["receipt_sha256"] = receipt_digest(genuine)
    ok_genuine, _ = verify_receipt_object(genuine)
    expect("genuine-receipt-verifies", ok_genuine)
    ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
    expect("forged-receipt-detected", not ok_forged, detail)
    with tempfile.TemporaryDirectory(prefix="hdb330-selftest-") as tmp:
        root = Path(tmp)
        rel = "referencia/pantallas/drafts-1440.png"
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
        links = _links_of(record)
        expect("frontmatter-links-parse", links.get("dependencies") == ["HOD-101"]
               and links.get("documentation") == ["doc-1"] and links.get("milestone") == "Entrega verificable",
               str(links))
    try:
        from PIL import Image
        import numpy as np

        with tempfile.TemporaryDirectory(prefix="hdb330-region-") as tmp:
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
            ok_same = region_compare330(ref_p, same_p, (0, 0, 400, 200), "drafts")
            ok_shift = region_compare330(ref_p, shifted_p, (0, 0, 400, 200), "drafts")
            expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
            expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
            sliced = base.copy()
            sliced[20:40, 20:60] = (255, 255, 255)
            sliced_p = Path(tmp) / "sliced.png"
            Image.fromarray(sliced).save(sliced_p)
            land = {
                "title": {"x": 20, "y": 20, "w": 40, "h": 20},
                "new_btn": {"x": 300, "y": 20, "w": 40, "h": 20},
                "edit_btn": {"x": 220, "y": 20, "w": 40, "h": 20},
                "box": {"x": 20, "y": 20, "w": 360, "h": 20},
            }
            ok_sliced = region_compare330(ref_p, sliced_p, (0, 0, 400, 200), "drafts", None, land, land)
            slices = ok_sliced.get("element_slices") or {}
            groups = slices.get("groups") or {}
            expect("element-slices-title", groups.get("titulo", {}).get("pixels_over") == 800, str(groups.get("titulo", {}).get("pixels_over")))
            expect("element-slices-title-raw", groups.get("titulo", {}).get("pixels_over_raw") == 800, str(groups.get("titulo", {}).get("pixels_over_raw")))
            expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
                   f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
    except ImportError as exc:
        print(f"HDB330-SELFTEST region-comparator: BLOCKED {exc}")
        failures.append("region-comparator-blocked")
    if failures:
        print(f"HDB330-SELFTEST result: FAIL failures={','.join(failures)}")
        return 1
    print("HDB330-SELFTEST result: PASS")
    return 0


def verify_mode(receipt_path: Path) -> int:
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        print(f"HDB330-VERIFY FAIL: cannot read receipt: {exc}")
        return 1
    ok, detail = verify_receipt_object(receipt)
    print(f"HDB330-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
    if not ok:
        return 1
    manifest_path = receipt_path.parent / "reference-manifest.json"
    if manifest_path.is_file():
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        expected = receipt.get("kit", {}).get("unique_references")
        actual_count = manifest.get("unique_references")
        digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
        print(f"HDB330-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
        if actual_count != expected or not digest_ok:
            return 1
    print(f"HDB330-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="R9-16 drafts and archive harness and receipt (HDB-330).")
    parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
    parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB330_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
    parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-330")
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






