#!/usr/bin/env python3
"""R9-26 guided tours harness and receipt (HDB-333).

Extends the R9 harness family (``hdb333_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the delivered R9-26 surface — the
Recorridos Studio page (ten-card grid with an Empezar action per
card) served by Rust over the guided-tour catalog that already
existed (``guided_tours.rs``, HDB-240: ten tours whose every step
points at a real capability, example actor/project/effects declared
per step, denied actions explained with a read-only alternative).
Starting a tour only navigates to the real destination and opens
the contextual guide bar; no step executes by itself and no seed
ever touches user data. Closing the bar returns focus to the
Empezar button that opened it.

Journeys run real keyboard travel in Playwright over the workspace
lab copy as Ilargia: Tab to each of the ten Empezar buttons, Enter,
record destination and effect (URL, landing heading, guide bar,
focus moves), prove record files byte-identical after pure
navigation, close with the keyboard and prove focus returns. The
two named Rust chains are then validated explicitly: question to
decision on a fixture task (ask, promote refused while unanswered,
answer, promote, decision record on disk) and agent to receipt
(claim as example-agent, evidence add/accept/list, execution
request/deliver/state receipt). Record files (``backlog/**/*.md``)
on disk are the independent oracle for every write; the HDB-319
sequential-save risk (no idempotency key on question/answer saves)
is declared, never hidden: the chain performs each write once.

Exit-code contract (no false successes), mirroring HDB-333:

- ``0`` — harness integrity holds (references verify, seed/CLI
  agrees, both capture runs agree, journeys executed, negatives
  detected). The product verdict lives in the receipt;
  ``--strict-product`` also exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered region (AC5 tolerances apply only inside it): the guide
state uses the content crop ``x=[234,W)`` desktop / ``x=[0,W)``
mobile, ``y=[0,H)`` (rail R9-02 excluded), for the three R9-26
rows of ``Visual.csv``/``Recorridos.csv`` (guide at three sizes).

Capture determinism: both capture runs execute the pristine seed
at the same workdir path. The shared seed archives numbering
placeholders (``R9-01 placeholder N``) that the prototype seed
does not have; the harness removes those placeholder files from
the lab copy only (declared in ``seed.placeholder_alignment``)
before capturing, exactly as in HDB-330/HDB-331/HDB-333. The
execution centre destination reached by tour 09 keeps the honest
HDB-329 visual FAIL at 1280/390 declared: this harness records its
real destination and effect and never repaints that FAIL as PASS.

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

STATES = ["guide"]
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
	intro_top = _rect_top(landmarks.get("intro"), _rect_bottom(landmarks.get("title"), 0))
	card1_bottom = _rect_bottom(landmarks.get("card1"), intro_top)
	return [
		("cabecera", 0, intro_top),
		("intro_primera_tarjeta", intro_top, card1_bottom),
		("resto", card1_bottom, height),
	]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	card = landmarks.get("card1")
	if card:
		points["card_paper"] = (card["x"] + card["w"] - 24.0, card["y"] + 10.0)
		points["page_bg_above_grid"] = (card["x"] + 12.0, max(0.0, card["y"] - 6.0))
	start = landmarks.get("start1")
	if start:
		points["start_paper"] = (start["x"] + 10.0, start["y"] + 8.0)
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
		("intro", _one(proto, "intro"), _one(cand, "intro")),
		("boton01", _one(proto, "start1"), _one(cand, "start1")),
		("tarjeta01", _one(proto, "card1"), _one(cand, "card1")),
		("tarjeta02", _one(proto, "card2"), _one(cand, "card2")),
		("tarjeta03", _one(proto, "card3"), _one(cand, "card3")),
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


def region_compare333(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str = "guide",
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


GUIDE_EDGE_KEYS = ("title", "intro", "card1", "card2", "card3", "start1", "start2", "start3")


def edge_compare333(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


PROTO_GUIDE_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const main = document.querySelector('#mainContent') || document.body;
  const boxes = Array.from(main.querySelectorAll('.box'));
  const intro = Array.from(main.querySelectorAll('p')).find(e => (e.textContent || '').includes('Los recorridos utilizan')) || null;
  const starts = Array.from(main.querySelectorAll('button')).filter(e => (e.textContent || '').trim() === 'Empezar');
  return {
    title: rect(document.querySelector('#workspace h1') || main.querySelector('h1') || document.querySelector('h1')),
    intro: rect(intro),
    card1: rect(boxes[0] || null),
    card2: rect(boxes[1] || null),
    card3: rect(boxes[2] || null),
    start1: rect(starts[0] || null),
    start2: rect(starts[1] || null),
    start3: rect(starts[2] || null),
  };
}
"""

CAND_GUIDE_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const intro = document.querySelector('.studio-guide-intro');
  return {
    title: rect(byId('studio-guide-title')),
    intro: rect(intro),
    card1: rect(byId('studio-guide-card-coordinate-three-projects')),
    card2: rect(byId('studio-guide-card-question-to-decision')),
    card3: rect(byId('studio-guide-card-team-manual')),
    start1: rect(byId('studio-guide-start-coordinate-three-projects')),
    start2: rect(byId('studio-guide-start-question-to-decision')),
    start3: rect(byId('studio-guide-start-team-manual')),
  };
}
"""



def _rail_open(page: Any, label: str) -> None:
    nav = page.locator("#rail button", has_text=label).first
    if not nav.is_visible():
        page.locator("#topbar button", has_text="Menú").first.click(timeout=10000)
        page.wait_for_timeout(500)
    nav.click(timeout=10000)


def _proto_open_guide(page: Any) -> None:
	_rail_open(page, "Recorridos")
	page.wait_for_function(
		"() => document.body && document.body.textContent.includes('Coordinar tres proyectos')",
		timeout=10000,
	)
	page.wait_for_timeout(500)


def _reference_path(kit_root: Path, state: str, width: int) -> Path:
	return kit_root / "referencia" / "pantallas" / f"guide-{width}.png"



def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
    """Render the kit prototype states locally: landmarks and raster check."""
    html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
    outdir = workdir / "proto-local"
    outdir.mkdir(parents=True, exist_ok=True)
    landmarks: dict[str, Any] = {}
    screenshots: dict[str, Path] = {}
    openers = {
		"guide": (lambda page: _proto_open_guide(page), PROTO_GUIDE_LANDMARKS_JS),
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
        cmp_result = region_compare333(reference, shot, box, state)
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
    interactive = {"start1", "start2", "start3", "card1", "card2", "card3"}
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
		if row.get("Caso") == "R9-26" and row.get("Estado") == state and int(row.get("Ancho") or 0) == width:
			return kit_root / row["Referencia"]
	return _reference_path(kit_root, state, width)



def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
	"""Capture the three Visual.csv R9-26 cases (guide x 3 sizes).

	Both runs capture the pristine seed (after the declared
	placeholder alignment of the lab copy) with no tour started:
	the grid alone is the R9-26 reference state.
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
			page.goto(server.address + "/projects/hod/guide")
			page.wait_for_selector('[data-testid="studio-guide-title"]', timeout=30000)
			page.wait_for_selector('[data-testid="studio-guide-start-coordinate-three-projects"]', timeout=30000)
			page.wait_for_timeout(700)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			cand_landmarks = page.evaluate(CAND_GUIDE_LANDMARKS_JS)
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(state, proto_landmarks, height)
			reference = _visual_reference(kit_root, state, width)
			box = region_box(state, width, height)
			pixels = region_compare333(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
			edges = edge_compare333(proto_landmarks, cand_landmarks, width, GUIDE_EDGE_KEYS)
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


GUIDE_TOUR_EXPECTATIONS = [
	("coordinate-three-projects", "Coordinar tres proyectos", "/board", ""),
	("question-to-decision", "Responder y documentar", "/board", "needsFeedback=true"),
	("team-manual", "Crear un manual de equipo", "/documentation", ""),
	("delegate-work", "Delegar trabajo", "/agents", ""),
	("test-a-tool", "Probar una herramienta", "/agents", ""),
	("resolve-conflict", "Resolver un conflicto", "/review", ""),
	("plan-delivery", "Planificar una entrega", "/milestones", ""),
	("recover-disconnect", "Recuperar tras desconexión", "/sync", ""),
	("agent-to-receipt", "Seguir una ejecución", "/execution", ""),
	("discover-and-safeguard", "Recuperar elementos", "/archived", ""),
]


def run_journeys(browser: Any, server: WsServer, binary: Path, workspace_copy: Path,
                 id_map: dict[str, Any], work_root: Path) -> tuple[dict[str, Any], WsServer]:
	"""Guided-tour journeys as Ilargia over the lab copy (HDB-333 / R9-26).

	Keyboard first: Tab to each Empezar button, Enter, and record
	the real destination and effect (URL, landing heading, guide
	bar, focus trajectory) with record files byte-identical after
	pure navigation. Explicit user actions in the destination are
	then validated with Rust on fixture tasks: question to decision
	and agent to receipt. Record files (``backlog/**/*.md``) are
	the write oracle; every changed file is attributed to its stage.
	"""
	hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
	pk_dir = workspace_copy / id_map["projects"]["PK"]["dir"]
	nd_dir = workspace_copy / id_map["projects"]["ND"]["dir"]
	project_dirs = {"HOD": hod_dir, "PK": pk_dir, "ND": nd_dir}
	journeys: dict[str, Any] = {}
	page_errors: list[str] = []
	initial = {name: _record_snapshot(directory) for name, directory in project_dirs.items()}
	expected_changed: set[str] = set()

	def mark_expected(project_dir: Path, record_id: str) -> None:
		info = _record_info(project_dir, record_id)
		if info.get("file"):
			prefix = {hod_dir: "HOD", pk_dir: "PK", nd_dir: "ND"}[project_dir]
			expected_changed.add(f"{prefix}:{info['file']}")

	def cli(args: list[str], cwd: Path) -> tuple[int, str]:
		code, out = _run_cli(binary, cwd, args)
		# Full output: downstream tails slice themselves, and the
		# execution chain extracts receipt ids from the complete
		# deliver/state JSON (S4: a 500-char tail hid :receipt:1/2).
		return code, out.strip()

	def stage_changes(before: dict[str, str], after: dict[str, str], prefix: str) -> list[str]:
		changed = [f"{prefix}:{key}" for key in _changed_keys(before, after)]
		expected_changed.update(changed)
		return changed

	try:
		fixture_q, code_q, _ = _create_task(binary, hod_dir, "Recorrido HDB-333 pregunta")
		fixture_a, code_a, _ = _create_task(binary, hod_dir, "Recorrido HDB-333 agente")
		for record_id in (fixture_q, fixture_a):
			if record_id:
				mark_expected(hod_dir, record_id)
		journeys["_fixture"] = {"question_task": fixture_q, "agent_task": fixture_a,
		                        "cli_exits": [code_q, code_a]}
		if not fixture_q or not fixture_a or code_q != 0 or code_a != 0:
			raise RuntimeError("fixture task creation failed")
	except Exception as exc:  # noqa: BLE001
		journeys["fixture"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}
		journeys["_tree_diff"] = {"ok": False, "changed": [], "unexpected": ["fixture-failed"]}
		journeys["_page_errors"] = page_errors
		return journeys, server
	fixture_q = journeys["_fixture"]["question_task"]
	fixture_a = journeys["_fixture"]["agent_task"]

	baseline = {name: _record_snapshot(directory) for name, directory in project_dirs.items()}

	context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
	                              timezone_id="Europe/Madrid", color_scheme="light")
	context.add_init_script(
		"try { localStorage.setItem('hodei.studioNavigation', 'on'); "
		"localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
	)

	def active_testid(page: Any) -> str | None:
		return page.evaluate("() => document.activeElement ? (document.activeElement.dataset.testid || null) : null")

	try:
		page = context.new_page()
		page.on("pageerror", lambda exc: page_errors.append(str(exc)))
		for tour_id, tour_title, dest_path, dest_query in GUIDE_TOUR_EXPECTATIONS:
			entry: dict[str, Any] = {"tour": tour_id, "title": tour_title}
			try:
				page.goto(server.address + "/projects/hod/guide")
				page.wait_for_selector('[data-testid="studio-guide-title"]', timeout=30000)
				page.wait_for_timeout(400)
				target = f"studio-guide-start-{tour_id}"
				previous = _record_snapshot(hod_dir)
				focused_at: int | None = None
				for tab_count in range(1, 91):
					page.keyboard.press("Tab")
					page.wait_for_timeout(25)
					if active_testid(page) == target:
						focused_at = tab_count
						break
				entry["tabs_to_focus"] = focused_at
				if focused_at is None:
					entry["result"] = "FAIL"
					entry["detail"] = "Empezar button unreachable by keyboard within 90 tabs"
					journeys[f"keyboard-{tour_id}"] = entry
					continue
				page.keyboard.press("Enter")
				page.wait_for_selector('[data-testid="studio-guide-bar"]', timeout=30000)
				page.wait_for_url(lambda url: dest_path in url, timeout=30000)
				page.wait_for_timeout(900)
				url_now = page.url
				bar_title = page.locator('[data-testid="studio-guide-bar-title"]').inner_text(timeout=10000).strip()
				heading = page.evaluate(
					"() => { const h = document.querySelector('h1,h2'); return h ? (h.textContent || '').trim().slice(0, 90) : ''; }"
				)
				focus_after_start = active_testid(page)
				try:
					page.wait_for_function(
						"() => document.activeElement && document.activeElement.dataset.testid === 'studio-guide-close'",
						timeout=6000,
					)
					focus_after_start = active_testid(page)
				except Exception:
					pass
				extra: dict[str, Any] = {}
				if tour_id == "test-a-tool":
					# S1: actually open the Agents console tab and prove
					# task.create + the JSON editor there, excluding the
					# guide bar text (which itself names task.create).
					# Nothing is run or written: zero_writes below is
					# taken after this probe.
					page.locator('[data-testid="studio-agents-tab-console"]').click(timeout=10000)
					page.wait_for_selector('[data-testid="studio-console-input"]', timeout=30000)
					page.wait_for_function(
						"() => { const c = document.body.cloneNode(true);"
						" c.querySelectorAll('[data-testid=\"studio-guide-bar\"]').forEach(e => e.remove());"
						" const vals = Array.from(document.querySelectorAll('textarea')).map(t => t.value || '');"
						" return ((c.textContent || '') + vals.join('\\n')).includes('task.create'); }",
						timeout=20000,
					)
					page.wait_for_timeout(400)
					console_probe = page.evaluate(
						"() => { const c = document.body.cloneNode(true);"
						" c.querySelectorAll('[data-testid=\"studio-guide-bar\"]').forEach(e => e.remove());"
						" const vals = Array.from(document.querySelectorAll('textarea')).map(t => t.value || '');"
						" const body_without_bar = (c.textContent || '') + vals.join('\\n');"
						" const tab = document.querySelector('[data-testid=\"studio-agents-tab-console\"]');"
						" const editor = document.querySelector('[data-testid=\"studio-console-input\"]');"
						" const editor_box = document.querySelector('[data-testid=\"studio-console-editor\"]');"
						" const rect = editor ? editor.getBoundingClientRect() : null;"
						" return {"
						" tab_pressed: tab ? tab.getAttribute('aria-pressed') === 'true' : false,"
						" editor_present: !!editor && editor.tagName === 'TEXTAREA'"
						" && !!rect && rect.width > 0 && rect.height > 0,"
						" editor_box_present: !!editor_box,"
						" body_without_bar_has_task_create: body_without_bar.includes('task.create'),"
						" console_area_has_task_create: editor_box"
						" ? ((editor_box.textContent || '') + vals.join('\\n')).includes('task.create') : false,"
						" }; }"
					)
					extra["console_tab_opened"] = bool(console_probe.get("tab_pressed"))
					extra["console_editor_present"] = bool(console_probe.get("editor_present"))
					extra["console_editor_box_present"] = bool(console_probe.get("editor_box_present"))
					extra["console_task_create_excluding_bar"] = bool(
						console_probe.get("body_without_bar_has_task_create"))
					extra["console_area_mentions_task_create"] = bool(
						console_probe.get("console_area_has_task_create"))
					extra["console_mentions_task_create"] = bool(
						console_probe.get("body_without_bar_has_task_create"))
					# Restore keyboard close: focus the bar close button
					# again so the Enter below closes by keyboard.
					page.locator('[data-testid="studio-guide-close"]').focus()
					focus_after_start = active_testid(page)
				if tour_id == "agent-to-receipt":
					extra["hdb329_visual_note"] = (
						"Centro de ejecuciones de HDB-329: FAIL visual honesto en 1280/390; "
						"aqui solo se registran destino y efecto reales, sin repintarlo a PASS."
					)
					extra["execution_controls_sample"] = page.evaluate(
						"() => Array.from(document.querySelectorAll('button')).slice(0, 8).map(b => (b.textContent || '').trim().slice(0, 40))"
					)
				zero_writes = _record_snapshot(hod_dir) == previous
				entry.update({
					"destination_url": url_now,
					"destination_path": dest_path,
					"query_ok": (dest_query in url_now) if dest_query else True,
					"bar_title": bar_title,
					"landing_heading": heading,
					"focus_after_start": focus_after_start,
					"zero_record_writes_on_navigation": zero_writes,
					**extra,
				})
				# Close with the keyboard: focus sits on Cerrar guía after starting.
				if focus_after_start == "studio-guide-close":
					page.keyboard.press("Enter")
				else:
					page.locator('[data-testid="studio-guide-close"]').click(timeout=10000)
				page.wait_for_url(lambda url: "/guide" in url, timeout=30000)
				try:
					page.wait_for_function(
						f"() => document.activeElement && document.activeElement.dataset.testid === '{target}'",
						timeout=10000,
					)
				except Exception:
					pass
				focus_after_close = active_testid(page)
				entry["focus_after_close"] = focus_after_close
				entry["closed_url"] = page.url
				ok = (
					bar_title == tour_title
					and entry["query_ok"]
					and zero_writes
					and focus_after_close == target
					and (tour_id != "test-a-tool" or (
						extra.get("console_tab_opened") is True
						and extra.get("console_editor_present") is True
						and extra.get("console_task_create_excluding_bar") is True
						and extra.get("console_area_mentions_task_create") is True))
				)
				entry["result"] = "PASS" if ok else "FAIL"
			except Exception as exc:  # noqa: BLE001
				entry["result"] = "FAIL"
				entry["detail"] = f"{type(exc).__name__}: {exc}"[:400]
			journeys[f"keyboard-{tour_id}"] = entry
		page.close()
	except Exception as exc:  # noqa: BLE001
		journeys["keyboard-stage"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"[:400]}
	context.close()

	# --- Chain 1: question to decision with Rust (explicit actions only). ---
	try:
		s0 = _record_snapshot(hod_dir)
		code_ask, out_ask = cli(["task", "ask", fixture_q, "¿Qué debe cubrir el recorrido guiado?"], hod_dir)
		s1 = _record_snapshot(hod_dir)
		task_path_q = _find_record(hod_dir, fixture_q, TASK_FOLDERS)
		task_text_1 = task_path_q.read_text(encoding="utf-8", errors="replace") if task_path_q else ""
		code_promote_early, out_promote_early = cli(["task", "promote-answer", fixture_q, "1"], hod_dir)
		s2 = _record_snapshot(hod_dir)
		code_answer, out_answer = cli(["task", "answer", fixture_q, "1", "Cubre Studio y la API local de Rust."], hod_dir)
		s3 = _record_snapshot(hod_dir)
		code_promote, out_promote = cli(["task", "promote-answer", fixture_q, "1"], hod_dir)
		s4 = _record_snapshot(hod_dir)
		new_after_promote = sorted(set(s4) - set(s3))
		changed_promote = _changed_keys(s3, s4)
		for key in changed_promote:
			expected_changed.add(f"HOD:{key}")
		task_path_q2 = _find_record(hod_dir, fixture_q, TASK_FOLDERS)
		task_text_2 = task_path_q2.read_text(encoding="utf-8", errors="replace") if task_path_q2 else ""
		decision_titles = []
		for key in new_after_promote:
			decision_path = hod_dir / key
			if decision_path.is_file():
				decision_titles.append(str(_frontmatter(decision_path).get("title") or key))
		journeys["pregunta-a-decision"] = {
			"result": "PASS" if (code_ask == 0 and "¿Qué debe cubrir el recorrido guiado?" in task_text_1
			                     and code_promote_early != 0 and s1 == s2
			                     and code_answer == 0 and "Cubre Studio y la API local de Rust." in task_text_2
			                     and code_promote == 0 and len(new_after_promote) >= 1) else "FAIL",
			"task": fixture_q,
			"ask_exit": code_ask, "ask_out_tail": out_ask[-200:],
			"promote_unanswered_exit": code_promote_early,
			"promote_unanswered_out_tail": out_promote_early[-200:],
			"promote_unanswered_zero_writes": s1 == s2,
			"answer_exit": code_answer,
			"promote_exit": code_promote, "promote_out_tail": out_promote[-250:],
			"new_decision_files": new_after_promote,
			"decision_titles": decision_titles,
			"changed_on_promote": changed_promote,
			"hdb319_risk_note": (
				"Guardado secuencial por pieza sin clave de idempotencia (HDB-319): "
				"esta cadena escribe cada pieza una sola vez, sin reintentos; "
				"si una respuesta se perdiera, pregunta o comentario podrían duplicarse."
			),
		}
		stage_changes(s0, s1, "HOD")
	except Exception as exc:  # noqa: BLE001
		journeys["pregunta-a-decision"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"[:400]}

	# --- Chain 2: agent to receipt with Rust (explicit actions only). ---
	try:
		target = fixture_a
		target_path = _find_record(hod_dir, fixture_a, TASK_FOLDERS)
		target_text = target_path.read_text(encoding="utf-8", errors="replace") if target_path else ""
		target_reason = "fixture task"
		if "Acceptance Criteria" not in target_text:
			candidate = _find_record(hod_dir, "HOD-101", TASK_FOLDERS)
			cand_text = candidate.read_text(encoding="utf-8", errors="replace") if candidate else ""
			if "Acceptance Criteria" in cand_text:
				target = "HOD-101"
				target_reason = "fixture without criteria; seed HOD-101 with criteria"
				mark_expected(hod_dir, target)
		s0 = _record_snapshot(hod_dir)
		code_claim, out_claim = cli(["task", "claim", target, "--actor", "example-agent"], hod_dir)
		code_add, out_add = cli(["task", "evidence", "add", target, "--criterion", "1",
		                         "--producer", "example-agent", "--method", "Recorrido guiado HDB-333",
		                         "--knowledge", "declared", "--result", "pass"], hod_dir)
		code_accept, out_accept = cli(["task", "evidence", "accept", target, "--criterion", "1",
		                               "--accept-by", "Ilargia"], hod_dir)
		code_list, out_list = cli(["task", "evidence", "list", target], hod_dir)
		code_accept_bad, out_accept_bad = cli(["task", "evidence", "accept", target, "--criterion", "99",
		                                       "--accept-by", "Ilargia"], hod_dir)
		code_list2, out_list2 = cli(["task", "evidence", "list", target], hod_dir)
		code_req, out_req = cli(["task", "execution", "request", target, "--criterion", "1",
		                         "--actor", "example-agent"], hod_dir)
		req_match = re.search(r"exec-[A-Za-z0-9]+", out_req)
		request_id = req_match.group(0) if req_match else None
		code_deliver, out_deliver = cli(["task", "execution", "deliver", target, "--criterion", "1",
		                                 "--request", request_id or ""], hod_dir)
		code_state, out_state = cli(["task", "execution", "state", target, "--criterion", "1",
		                             "--request", request_id or ""], hod_dir)
		s1 = _record_snapshot(hod_dir)
		stage_changes(s0, s1, "HOD")
		# S4: receipt ids as their own fields, extracted from the
		# full deliver/state output (the persisted 500-char tails
		# alone did not show the :receipt:1/2 literal).
		def _receipt_ids(text: str) -> list[str]:
			found = re.findall(r"exec-[A-Za-z0-9]+:receipt:\d+", text)
			return sorted(set(found), key=lambda r: (r.rsplit(":", 1)[0], int(r.rsplit(":", 1)[1])))

		receipt_ids_deliver = _receipt_ids(out_deliver)
		receipt_ids_state = _receipt_ids(out_state)
		receipt_ids_all = sorted(set(receipt_ids_deliver) | set(receipt_ids_state),
		                         key=lambda r: (r.rsplit(":", 1)[0], int(r.rsplit(":", 1)[1])))
		has_receipt_1 = any(r.endswith(":receipt:1") for r in receipt_ids_all)
		has_receipt_2 = any(r.endswith(":receipt:2") for r in receipt_ids_all)
		result_pass_deliver = re.search(r'"result"\s*:\s*"pass"', out_deliver) is not None
		result_pass_state = re.search(r'"result"\s*:\s*"pass"', out_state) is not None
		journeys["agente-a-recibo"] = {
			"result": "PASS" if (code_claim == 0 and code_add == 0 and code_accept == 0
			                     and code_list == 0 and code_accept_bad != 0 and out_list == out_list2
			                     and code_req == 0 and code_deliver == 0 and code_state == 0
			                     and len(out_state.strip()) > 0
			                     and has_receipt_1 and has_receipt_2
			                     and (result_pass_deliver or result_pass_state)) else "FAIL",
			"task": target, "target_reason": target_reason,
			"claim_exit": code_claim,
			"evidence_add_exit": code_add, "evidence_add_out_tail": out_add[-250:],
			"evidence_accept_exit": code_accept,
			"evidence_list_exit": code_list, "evidence_list_out_tail": out_list[-400:],
			"evidence_accept_unknown_criterion_exit": code_accept_bad,
			"list_unchanged_after_refusal": out_list == out_list2,
			"execution_request_exit": code_req, "execution_request_id": request_id,
			"execution_request_out_tail": out_req[-250:],
			"evidence_accept_out_tail": out_accept[-250:],
			"execution_deliver_out_tail": out_deliver[-400:],
			"execution_deliver_exit": code_deliver,
			"execution_state_exit": code_state,
			"execution_state_out_tail": out_state[-500:],
			"execution_receipt_ids_deliver": receipt_ids_deliver,
			"execution_receipt_ids_state": receipt_ids_state,
			"execution_receipt_ids": receipt_ids_all,
			"execution_result_pass_deliver": result_pass_deliver,
			"execution_result_pass_state": result_pass_state,
			"changed_record_files": _changed_keys(s0, s1),
		}
	except Exception as exc:  # noqa: BLE001
		journeys["agente-a-recibo"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"[:400]}

	final = {name: _record_snapshot(directory) for name, directory in project_dirs.items()}
	changed_all: list[str] = []
	for name in ("HOD", "PK", "ND"):
		changed_all.extend(f"{name}:{key}" for key in _changed_keys(initial[name], final[name]))
	unexpected = sorted(set(changed_all) - expected_changed)
	journeys["_tree_diff"] = {
		"ok": not unexpected,
		"changed": sorted(changed_all),
		"expected": sorted(expected_changed),
		"unexpected": unexpected,
		"note": "keyboard navigation phase proved zero writes per card; fixture and chain stages attribute every changed record file",
	}
	journeys["_page_errors"] = page_errors
	return journeys, server



def api_negatives(server: WsServer, binary: Path, workspace_copy: Path,
                  id_map: dict[str, Any]) -> dict[str, Any]:
	"""Rust denial/absent negatives behind the guide (tour 10 contract).

	Uses the served capability catalog: a read-permission actor is
	denied a mutating capability with an alternative, while an
	unknown capability stays absent. The GUI bar mirrors this
	resolution; the hosted/snapshot profile that flips ``canWrite``
	in the browser is NOT_RUN (see NOT_RUN list).
	"""
	hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
	code_denied, out_denied = _run_cli(
		binary, hod_dir,
		["capabilities", "describe", "task.promote-answer", "--actor", "ana", "--permission", "read", "--json"],
	)
	code_absent, out_absent = _run_cli(
		binary, hod_dir,
		["capabilities", "describe", "task.no-existe-hdb333", "--actor", "ana", "--permission", "read", "--json"],
	)
	code_avail, out_avail = _run_cli(
		binary, hod_dir,
		["capabilities", "describe", "task.view", "--actor", "ana", "--permission", "read", "--json"],
	)

	def status_of(raw: str) -> str:
		try:
			doc = json.loads(raw[raw.index("{"):]) if "{" in raw else {}
			return str(doc.get("status") or (doc.get("capability") or {}).get("status") or "")
		except Exception:
			return ""

	def reason_of(raw: str) -> str:
		try:
			doc = json.loads(raw[raw.index("{"):]) if "{" in raw else {}
			return str(doc.get("reason") or (doc.get("capability") or {}).get("reason") or "")
		except Exception:
			return ""

	denied_status = status_of(out_denied)
	absent_status = status_of(out_absent)
	avail_status = status_of(out_avail)
	checks = {
		"denied-is-denied-not-absent": denied_status == "denied",
		"denied-reason-permission": reason_of(out_denied) == "permission-denied",
		"unknown-is-absent": absent_status == "absent",
		"read-only-alternative-available": avail_status == "available",
	}
	return {
		"checks": checks,
		"denied": {"exit": code_denied, "status": denied_status, "reason": reason_of(out_denied),
		           "out_tail": out_denied.strip()[-400:]},
		"absent": {"exit": code_absent, "status": absent_status, "reason": reason_of(out_absent)},
		"available_read_only": {"exit": code_avail, "status": avail_status},
		"note": "three-way resolution served by Rust capabilities describe; GUI denial profile (snapshot/hosted) declared NOT_RUN",
	}



def _fmt_num(value: Any) -> str:
    number = float(value)
    return str(int(number)) if number == int(number) else f"{number:g}"


def _fmt_es(value: float) -> str:
    text = f"{float(value):g}".replace(".", ",")
    return text if "," in text else text + ",0"


def build_exceptions(run1_cases: list[dict[str, Any]], proto_landmarks: dict[str, Any],
                       same_rasterizer: dict[str, Any] | None, kit_root: Path) -> dict[str, Any]:
	"""Measured exceptions for the guide region (run1 slices)."""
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
			"guia en recorte de contenido x=[234,W) escritorio / x=[0,W) movil, y=[0,H), "
			"para las tres filas R9-26 (Visual.csv y Recorridos.csv); el rail (R9-02) queda fuera "
			f"y el topbar compartido entra en el recorte, con su residuo en el resto medido "
			f"(guia: {remainder('guide', 1440)} px a 1440, {remainder('guide', 1280)} px a 1280, {remainder('guide', 390)} px a 390). "
			f"Bordes en tolerancia (max {_fmt_es(edge_desktop)} px escritorio / {_fmt_es(edge_mobile)} px movil, tolerancia 4/6) "
			f"y planos a {_fmt_num(flat_max)} (el suelo del rasterizador del kit sin candidato es {floor_text}). "
			"Ninguna excepcion convierte un FAIL numerico en PASS: el veredicto de producto se lee de los casos, "
			"con el exceso descompuesto en bandas y en elementos."
		),
		"tarjetas": (
			f"slice tarjeta01 de {masked('guide', 1440, 'tarjeta01')} px a 1440 "
			f"({masked('guide', 1280, 'tarjeta01')} px a 1280, {masked('guide', 390, 'tarjeta01')} px a 390), "
			f"tarjeta02 de {masked('guide', 1440, 'tarjeta02')} px a 1440 "
			f"({masked('guide', 1280, 'tarjeta02')} px a 1280, {masked('guide', 390, 'tarjeta02')} px a 390) y "
			f"tarjeta03 de {masked('guide', 1440, 'tarjeta03')} px a 1440 "
			f"({masked('guide', 1280, 'tarjeta03')} px a 1280, {masked('guide', 390, 'tarjeta03')} px a 390): "
			"la rejilla conserva numero, titulo, descripcion y boton Empezar del prototipo; "
			"la separacion visual ejemplo/actividad real vive en la barra contextual del destino "
			"(insignia, actor, proyecto y efectos), nunca en la captura pristine de la rejilla."
		),
		"destinos": (
			"El destino de la tarjeta 09 (Ejecuciones) conserva el FAIL visual de HDB-329 en 1280/390: "
			"el recorrido registra URL, encabezado y controles reales sin repintar ese FAIL; "
			"el veredicto de producto de HDB-333 cubre la pagina Recorridos servida. "
			"La tarjeta 10 sigue el destino del prototipo (Archivo); el recorrido 10 del catalogo Rust "
			"(discover-and-safeguard) se acredita por el focal de denegacion y por instructions.get, "
			"sin inventar un catalogo paralelo."
		),
	}



NOT_RUN = [
	"Lector de pantalla real y pintura en pixeles del anillo de foco (roles, foco y teclado ejercitados por DOM en los recorridos; el recorrido por teclado es del arnes headless, no de un teclado fisico de usuario).",
	"Navegador real de la persona fuera del Chromium headless del arnes (no se afirma Safari, Firefox ni el navegador instalado).",
	"Denegacion en la GUI bajo perfil sin escritura (snapshot hospedado): el servidor local del arnes es escribible y con HODEI_BOARDS_HOSTED_MODE=1 el binario local ni arranca; la resolucion denegada/con su alternativa de solo lectura se acredita con Rust (capabilities describe y el focal guided_tours persistido), nunca con un PASS fingido en la barra.",
	"Recorridos en perfil hospedado (la pagina es superficie del perfil local; no hay cobertura hospedada ejecutable sobre el binario local).",
	"Correccion independiente (primera evidencia de R9-26).",
]

RISKS = [
	"La guia nunca ejecuta pasos: Empezar solo navega y abre la barra contextual; toda escritura exige la accion explicita de la persona en el destino, sobre sus datos reales. Los ejemplos se apoyan en el espacio aislado de HDB-240 (actor, proyecto y efectos declarados en la barra) y el focal de ejemplo prueba que reset/exit preservan el proyecto activo.",
	"El guardado secuencial por pieza de HDB-319 no lleva clave de idempotencia: si una respuesta se pierde tras escribir, repetir pregunta/comentario puede duplicar. La cadena pregunta-a-decision escribe cada pieza una sola vez y declara el riesgo en su entrada del recibo.",
	"El centro de ejecuciones (destino de la tarjeta 09) conserva el FAIL visual honesto de HDB-329 en 1280x720 y 390x844: el recorrido registra destino, encabezado y controles reales y no lo convierte en PASS; la cadena agente-a-recibo se valida por la CLI de Rust (claim, evidencia, ejecucion).",
	"La tarjeta 10 del prototipo (Recuperar elementos -> Archivo) no coincide uno a uno con el recorrido 10 del catalogo Rust (discover-and-safeguard -> instructions.get): la pagina sigue los textos y destinos del prototipo (referencia visual R9-26) y el catalogo Rust conserva su recorrido 10, acreditado por el focal y por la alternativa de solo lectura; no se inventa un catalogo paralelo en la pagina.",
	"La barra de guia vive en sessionStorage de la pestana: cerrar la pestana descarta el contexto sin tocar dato alguno, y reabrir Recorridos no restaura la barra; el foco solo se devuelve al cerrar con la barra activa.",
]



def default_binary() -> Path | None:
    return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
    proc = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "status", "--porcelain"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
    )
    raw = proc.stdout if proc.returncode == 0 else ""
    lines = [line for line in raw.splitlines() if "compat/evidence/hdb-333" not in line]
    return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary or default_binary()
    kit_root: Path = args.kit
    if not binary or not Path(binary).is_file():
        print("HDB333 BLOCKED: release binary not found (build it or pass --binary)")
        return 2
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB333 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
        return 2
    try:
        from playwright.sync_api import sync_playwright  # noqa: F401
    except Exception as exc:  # noqa: BLE001
        print(f"HDB333 BLOCKED: playwright unavailable: {exc}")
        return 2

    integrity_failures: list[str] = []
    out_dir: Path = args.out
    out_dir.mkdir(parents=True, exist_ok=True)
    work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb333-"))
    receipt: dict[str, Any] = {
        "tarea": "HDB-333",
        "alcance": "R9-26 recorridos de Studio: pagina Recorridos servida por Rust con la rejilla de diez tarjetas del prototipo y accion Empezar conectada al catalogo de recorridos guiados ya entregado (guided_tours.rs HDB-240: diez recorridos, cada paso con capacidad real, actor, proyecto ejemplo y efectos declarados, denegacion explicada con alternativa de solo lectura y espacio de ejemplos aislado cuyo reset/exit preservan el proyecto activo), guia contextual sobre cada destino real sin ejecutar mutacion alguna desde la guia y cierre con retorno de foco; cadenas pregunta-a-decision (HDB-319/HDB-326) y agente-a-recibo (HDB-328/HDB-329) validadas con Rust sobre la copia de laboratorio",
        "metodo": {
            "regions": "guide content crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded)",
            "bands": "cabecera/intro_primera_tarjeta/resto cut at the intro top and first card bottom, at DOM landmarks measured on the locally rendered prototype",
            "pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
            "edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is GUIDE_EDGE_KEYS",
            "flats": "median RGB patches within +/-5 per channel at landmark-derived points",
            "journeys": "real keyboard travel in Playwright over the workspace lab copy as Ilargia: Tab to each of the ten Empezar buttons, Enter to the real destination, record URL/landing heading/guide bar/focus trajectory with record files byte-identical after pure navigation, close with the keyboard and prove focus returns to the opener; then explicit Rust chains on fixture tasks (task ask/promote-refused/answer/promote to a decision record on disk; task claim as example-agent, evidence add/accept/list, execution request/deliver/state receipt) with unknown-criterion refusal; capability denial/absent contrast via capabilities describe; record files backlog/**/*.md are the write oracle with per-stage attribution",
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
            "r9_26_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-26"),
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
        bo_env = os.environ.get("HDB333_BUILD_ONCE", "")
        bo_path = Path(bo_env) if bo_env else None
        if bo_path is not None and bo_path.is_file():
            bo_doc = json.loads(bo_path.read_text(encoding="utf-8"))
            bo_artifact = (bo_doc.get("artifact") or {}).get("sha256")
            receipt["binario"]["build_once_receipt"] = {
                "file": bo_path.name,
                "sha256": sha256_file(bo_path),
                "source_sha": bo_doc.get("source_sha"),
                "artifact_sha256": bo_artifact,
                "artifact_matches": bo_artifact == receipt["binario"].get("sha256"),
            }
            if not receipt["binario"]["build_once_receipt"]["artifact_matches"]:
                integrity_failures.append("build-once receipt artifact does not match the tested binary")
        else:
            receipt["binario"]["build_once_receipt"] = "NOT_FOUND"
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
            "guide region within R9-26 tolerances and journeys pass"
            if product_pass else
            "guide region diverges from Studio or a journey failed; see visual cases, journeys, negatives_api, tree_diff and exceptions (excess decomposed in bands and element_slices)")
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
        print(f"HDB333 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
    print(f"HDB333 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
    print(f"HDB333 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
    print(f"HDB333 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
    if integrity_failures:
        return 1
    if args.strict_product and receipt.get("verdict") != "PASS":
        return 1
    return 0


def self_test() -> int:
    """Offline negatives: forged receipt, substituted reference, region drift, slices, frontmatter."""
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB333-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
        if not ok:
            failures.append(name)

    genuine = {"tarea": "HDB-333", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
    genuine["receipt_sha256"] = receipt_digest(genuine)
    ok_genuine, _ = verify_receipt_object(genuine)
    expect("genuine-receipt-verifies", ok_genuine)
    ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
    expect("forged-receipt-detected", not ok_forged, detail)
    with tempfile.TemporaryDirectory(prefix="hdb333-selftest-") as tmp:
        root = Path(tmp)
        rel = "referencia/pantallas/guide-1440.png"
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

        with tempfile.TemporaryDirectory(prefix="hdb333-region-") as tmp:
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
            ok_same = region_compare333(ref_p, same_p, (0, 0, 400, 200), "guide")
            ok_shift = region_compare333(ref_p, shifted_p, (0, 0, 400, 200), "guide")
            expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
            expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
            sliced = base.copy()
            sliced[20:40, 20:60] = (255, 255, 255)
            sliced_p = Path(tmp) / "sliced.png"
            Image.fromarray(sliced).save(sliced_p)
            land = {
                "title": {"x": 20, "y": 20, "w": 40, "h": 20},
                "start1": {"x": 300, "y": 20, "w": 40, "h": 20},
                "card1": {"x": 20, "y": 20, "w": 360, "h": 20},
            }
            ok_sliced = region_compare333(ref_p, sliced_p, (0, 0, 400, 200), "guide", None, land, land)
            slices = ok_sliced.get("element_slices") or {}
            groups = slices.get("groups") or {}
            expect("element-slices-title", groups.get("titulo", {}).get("pixels_over") == 800, str(groups.get("titulo", {}).get("pixels_over")))
            expect("element-slices-title-raw", groups.get("titulo", {}).get("pixels_over_raw") == 800, str(groups.get("titulo", {}).get("pixels_over_raw")))
            expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
                   f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
    except ImportError as exc:
        print(f"HDB333-SELFTEST region-comparator: BLOCKED {exc}")
        failures.append("region-comparator-blocked")
    if failures:
        print(f"HDB333-SELFTEST result: FAIL failures={','.join(failures)}")
        return 1
    print("HDB333-SELFTEST result: PASS")
    return 0


def verify_mode(receipt_path: Path) -> int:
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        print(f"HDB333-VERIFY FAIL: cannot read receipt: {exc}")
        return 1
    ok, detail = verify_receipt_object(receipt)
    print(f"HDB333-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
    if not ok:
        return 1
    manifest_path = receipt_path.parent / "reference-manifest.json"
    if manifest_path.is_file():
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        expected = receipt.get("kit", {}).get("unique_references")
        actual_count = manifest.get("unique_references")
        digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
        print(f"HDB333-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
        if actual_count != expected or not digest_ok:
            return 1
    print(f"HDB333-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="R9-26 guided tours harness and receipt (HDB-333).")
    parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
    parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB333_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
    parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-333")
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










