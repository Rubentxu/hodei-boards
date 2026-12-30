"""R9-24 statistics harness and receipt (HDB-325).

Extends the R9 harness family (``hdb325_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the delivered R9-24 surface —
Estadísticas (stats: totals, status/priority/assignee bars and
the attention flow served by Rust) — over the workspace lab copy.
Journeys open the workload-by-assignee indicator and a blocker
from the attention flow, compare the explained collection
concrete IDs and totals against an independent CLI read
(``task list --json``), and come back keeping project/actor scope
and the origin filters visible; the zero-data negative runs over
a real empty project in the UI and by API, and the incomplete-
coverage negative (foreign shell scope) declares unknown with
null totals instead of counting as zero.

Exit-code contract (no false successes), mirroring HDB-324:

- ``0`` — harness integrity holds (references verify, seed/CLI
  agrees, both capture runs agree, journeys executed, negatives
  detected). The product verdict lives in the receipt;
  ``--strict-product`` also exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered region (AC5 tolerances apply only inside it):
stats — content crop ``x=[234,W)`` desktop / ``x=[0,W)``
mobile, ``y=[0,H)`` (rail R9-02 excluded).

Bands and element slices inside the region derive from DOM
landmarks measured on the prototype rendered locally in this same
Chromium; slice attribution reconciles exactly against the region
total (sum + remainder) for every case.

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
from hdb309_receipt import WsServer, inter_woff2_fingerprint, served_inter_fingerprint  # noqa: E402
from hdb311_receipt import _pixel_box, _rect_delta, flat_compare  # noqa: E402

STATES = ["stats"]
PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
RAIL_WIDTH = 234


def region_box(state: str, width: int, height: int) -> tuple[int, int, int, int]:
	"""Delivered region (x0, y0, x1, y1) for a state at a viewport size."""
	# Both R9-24 surfaces: the content area; the rail belongs to R9-02.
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
	tri_bottom = _rect_bottom(landmarks.get("status_card_1"), 270)
	cols_top = _band_int(landmarks, "resp_box", tri_bottom + 40)
	cols_bottom = _rect_bottom(landmarks.get("resp_box"), cols_top + 320)
	return [
		("cabecera_estados", 0, tri_bottom),
		("carga_y_prioridad", tri_bottom, cols_bottom),
		("atencion", cols_bottom, height),
	]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	card = landmarks.get("status_card_1")
	if card:
		points["card1_paper"] = (card["x"] + 6.0, card["y"] + 6.0)
	track = landmarks.get("track_1")
	if track:
		points["track_green"] = (track["x"] + 5.0, track["y"] + track["h"] / 2.0)
	box = landmarks.get("resp_box")
	if box:
		points["resp_paper"] = (box["x"] + 6.0, box["y"] + 6.0)
	return {
		name: (cx, cy)
		for name, (cx, cy) in points.items()
		if 2.0 <= cx <= width - 3.0 and 2.0 <= cy <= height - 3.0
	}


def _one(source: dict[str, Any], key: str) -> list[Any]:
	rect = source.get(key)
	return [rect] if rect else []


def _slice_groups(state: str, proto: dict[str, Any], cand: dict[str, Any]) -> list[tuple[str, list[Any], list[Any]]]:
	"""Ordered (name, prototype rects, candidate rects) slice groups."""
	groups = [
		("titulo", _one(proto, "title"), _one(cand, "title")),
		("tarjeta_estado_1", _one(proto, "status_card_1"), _one(cand, "status_card_1")),
		("tarjeta_estado_2", _one(proto, "status_card_2"), _one(cand, "status_card_2")),
		("tarjeta_estado_3", _one(proto, "status_card_3"), _one(cand, "status_card_3")),
		("contador_1", _one(proto, "status_count_1"), _one(cand, "status_count_1")),
		("barra_1", _one(proto, "track_1"), _one(cand, "track_1")),
		("responsable_caja", _one(proto, "resp_box"), _one(cand, "resp_box")),
		("responsable_fila_1", _one(proto, "resp_row_1"), _one(cand, "resp_row_1")),
		("prioridad_caja", _one(proto, "prio_box"), _one(cand, "prio_box")),
		("prioridad_fila_1", _one(proto, "prio_row_1"), _one(cand, "prio_row_1")),
		("atencion_titulo", _one(proto, "attention_title"), _one(cand, "attention_title")),
		("atencion_fila_1", _one(proto, "attention_row_1"), _one(cand, "attention_row_1")),
		("atencion_fila_2", _one(proto, "attention_row_2"), _one(cand, "attention_row_2")),
		("atencion_fila_3", _one(proto, "attention_row_3"), _one(cand, "attention_row_3")),
	]
	return [(name, [r for r in rects if r], [r for r in cand_rects if r]) for name, rects, cand_rects in groups]


def element_slice_counts(diff: Any, box: tuple[int, int, int, int], state: str,
                         proto: dict[str, Any], cand: dict[str, Any]) -> dict[str, Any]:
	"""Masked pixel attribution over prototype element rects, in order.

	Each pixel over the threshold is attributed to the first slice group
	whose rounded prototype rects (clipped to the delivered region)
	contain it, so the groups plus the remainder reconcile exactly with
	the region total even where rects overlap.
	"""
	import numpy as np

	rx0, ry0 = box[0], box[1]
	claimed = np.zeros(diff.shape, dtype=bool)
	out: dict[str, Any] = {}
	total = 0
	for name, proto_rects, cand_rects in _slice_groups(state, proto, cand):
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
			"rects clipped to the delivered region, attributed in slice-group "
			"order with a claimed mask"),
		"groups": out,
		"sum_pixels_over": total,
		"region_pixels_over": region_total,
		"remainder_pixels_over": region_total - total,
		"remainder_note": (
			"El resto no atribuido a rects del prototipo vive entero en la franja del topbar "
			"compartido sobre el titulo (y=24..35 en escritorio), fuera de los rects de "
			"slice, no en huecos entre rects; es inferencia causal localizada sobre el "
			"topbar, no medicion del propio slicer; el slicer solo mide los grupos."),
	}


def region_compare325(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str = "docs",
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


STATS_EDGE_KEYS = (
	"title", "status_card_1", "status_card_2", "status_card_3",
	"status_count_1", "track_1",
	"resp_box", "resp_row_1", "resp_row_2",
	"prio_box", "prio_row_1",
	"attention_title",
)

def edge_compare325(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


PROTO_STATS_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const ws = document.querySelector('#workspace') || document.body;
  const main = document.querySelector('#mainContent') || ws;
  const h1 = Array.from(ws.querySelectorAll('h1')).find(e => (e.textContent || '').includes('Estadísticas')) || ws.querySelector('h1');
  const cards = main ? Array.from(main.querySelectorAll('.tri .box')) : [];
  const boxes = main ? Array.from(main.querySelectorAll('.cols .box')) : [];
  const rowsIn = (box) => box ? Array.from(box.querySelectorAll('.row')) : [];
  const respRows = rowsIn(boxes[0]);
  const prioRows = rowsIn(boxes[1]);
  const h2s = main ? Array.from(main.querySelectorAll('h2')) : [];
  const attTitle = h2s.find(e => (e.textContent || '').includes('Trabajo que requiere atención')) || null;
  const attRows = attTitle ? Array.from(attTitle.nextElementSibling ? attTitle.nextElementSibling.querySelectorAll('.box') : []) : [];
  return {
    topbar: rect(document.querySelector('#topbar')),
    title: rect(h1),
    status_card_1: rect(cards[0]),
    status_card_2: rect(cards[1]),
    status_card_3: rect(cards[2]),
    status_count_1: rect(cards[0] ? cards[0].querySelector('h1') : null),
    track_1: rect(cards[0] ? cards[0].querySelector('.track') : null),
    resp_box: rect(boxes[0]),
    resp_row_1: rect(respRows[0]),
    resp_row_2: rect(respRows[1]),
    prio_box: rect(boxes[1]),
    prio_row_1: rect(prioRows[0]),
    attention_title: rect(attTitle),
    attention_row_1: rect(attRows[0]),
    attention_row_2: rect(attRows[1]),
    attention_row_3: rect(attRows[2]),
  };
}
"""

CAND_STATS_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  const all = (t) => Array.from(document.querySelectorAll(`[data-testid="${t}"]`));
  const cards = all('studio-stats-status-card');
  const respRows = all('studio-stats-assignee-row');
  const prioRows = all('studio-stats-priority-row');
  const attRows = all('studio-stats-attention-row');
  return {
    topbar: rect(document.querySelector('[data-testid="studio-topbar"]')),
    title: rect(byId('studio-stats-title')),
    status_card_1: rect(cards[0]),
    status_card_2: rect(cards[1]),
    status_card_3: rect(cards[2]),
    status_count_1: rect(cards[0] ? cards[0].querySelector('[data-testid="studio-stats-status-count"]') : null),
    track_1: rect(cards[0] ? cards[0].querySelector('[data-testid="studio-stats-track"]') : null),
    resp_box: rect(byId('studio-stats-assignees')),
    resp_row_1: rect(respRows[0]),
    resp_row_2: rect(respRows[1]),
    prio_box: rect(byId('studio-stats-priorities')),
    prio_row_1: rect(prioRows[0]),
    attention_title: rect(byId('studio-stats-attention-title')),
    attention_row_1: rect(attRows[0]),
    attention_row_2: rect(attRows[1]),
    attention_row_3: rect(attRows[2]),
  };
}
"""

def _proto_open_stats(page) -> None:
	"""Open the prototype Estadísticas view through its own rail."""
	if page.viewport_size["width"] <= 390:
		page.locator("#topbar button").first.click()
	page.locator("#rail button", has_text="Estadísticas").first.click()
	try:
		page.wait_for_selector(".tri .box", timeout=20000)
		page.wait_for_function(
			"() => (document.querySelector('#mainContent') || document.body).textContent.includes('Trabajo que requiere atención')",
			timeout=20000,
		)
	except Exception as error:
		raise PrototypeRender(
			f"prototype stats view did not render: {_short(page.content(), 300)}"
		) from error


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
		"stats": (_proto_open_stats, PROTO_STATS_LANDMARKS_JS),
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
		cmp_result = region_compare325(reference, shot, box, state)
		same_rasterizer[key] = {
			"pct_over_threshold": cmp_result.get("pct_over_threshold"),
			"pixels_over": cmp_result.get("pixels_over"),
			"region_pixels": cmp_result.get("region_pixels"),
		}
	return {"landmarks": landmarks, "screenshots": screenshots, "same_rasterizer": same_rasterizer}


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
	interactive = {"status_card_1", "status_card_2", "status_card_3", "resp_row_1", "resp_row_2", "prio_row_1", "attention_row_1", "attention_row_2", "attention_row_3"}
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


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
				   runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
	"""Capture the three Visual.csv R9-24 cases (stats x 3 sizes)."""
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
			page.goto(server.address + "/projects/hod/statistics")
			page.wait_for_selector('[data-testid="studio-stats-status-card"]', timeout=30000)
			page.wait_for_function(
				"() => { const cards = document.querySelectorAll('[data-testid=\"studio-stats-status-card\"]');"
				" const counts = Array.from(document.querySelectorAll('[data-testid=\"studio-stats-status-count\"]')).map(e => e.textContent.trim());"
				" return cards.length >= 3 && counts[0] === '4' && counts[1] === '3' && counts[2] === '3'"
				" && document.querySelector('[data-testid=\"studio-stats-attention-row\"]') !== null; }",
				timeout=30000,
			)
			page.wait_for_timeout(1000)
			page.evaluate("document.fonts.ready")
			shot = outdir / f"{state}-{width}.png"
			page.screenshot(path=str(shot), animations="disabled")
			cand_landmarks = page.evaluate(CAND_STATS_LANDMARKS_JS)
			proto_landmarks = proto["landmarks"][f"{state}-{width}"]
			bands = bands_from_landmarks(state, proto_landmarks, height)
			reference = _reference_path(kit_root, state, width)
			box = region_box(state, width, height)
			pixels = region_compare325(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
			edges = edge_compare325(proto_landmarks, cand_landmarks, width, STATS_EDGE_KEYS)
			flats = flat_compare(reference, shot, flat_points(state, proto_landmarks, width, height))
			verdict = ("REQUIERE_REVISION"
					   if pixels.get("verdict") == "REQUIERE_REVISION" and edges["pass"] and flats["pass"]
					   else "DIFERENCIA")
			cases.append({
				"state": state, "width": width, "height": height,
				"reference": str(reference.relative_to(kit_root)),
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


def _run_cli(binary: Path, cwd: Path, args: list[str]) -> tuple[int, str]:
	proc = subprocess.run(
		[str(binary), *args], cwd=str(cwd), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
		text=True, check=False, timeout=120,
	)
	return proc.returncode, (proc.stdout + proc.stderr)


def _tree_snapshot_workspace(workspace_copy: Path) -> dict[str, str]:
	"""SHA-256 of every file in a workspace copy, backlog-relative.

	Skips lock/cache/dotfile internals the same way the harness
	family does (``*.lock``, ``cache/``, ``backlog/.`` entries), so a
	comparable before/after proves exactly what a journey wrote.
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


def _cli_doc_view(binary: Path, project_dir: Path, doc_id: str) -> str:
	# Binary capture: text mode would translate CRLF to LF through
	# universal newlines and hide the exact stored line endings.
	proc = subprocess.run(
		[str(binary), "doc", "view", doc_id], cwd=str(project_dir),
		stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False, timeout=120,
	)
	if proc.returncode != 0:
		raise RuntimeError(f"doc view {doc_id} failed rc={proc.returncode}: {(proc.stdout + proc.stderr)[:300]}")
	# The CLI prints the stored source plus its own trailing newline.
	text = proc.stdout.decode("utf-8")
	return text[:-1] if text.endswith("\n") else text


def _split_frontmatter(source: str) -> tuple[str, str]:
	lines = source.split("\n")
	if not lines or lines[0].strip() != "---":
		return "", source
	for idx in range(1, len(lines)):
		if lines[idx].strip() == "---":
			return "\n".join(lines[: idx + 1]), "\n".join(lines[idx + 1:])
	return "", source


def _api_json(server: WsServer, path: str) -> dict[str, Any]:
	if path.startswith("/api/"):
		path = "/projects/hod" + path
	with urllib.request.urlopen(server.address + path, timeout=20) as resp:
		return json.loads(resp.read().decode("utf-8"))


def _api_call(server: WsServer, method: str, path: str, body: dict[str, Any] | None = None) -> dict[str, Any]:
	data = json.dumps(body).encode("utf-8") if body is not None else None
	req = urllib.request.Request(
		server.address + path, data=data,
		headers={"Content-Type": "application/json"}, method=method)
	try:
		with urllib.request.urlopen(req, timeout=20) as resp:
			raw = resp.read().decode("utf-8", "replace")
			status = resp.status
	except urllib.error.HTTPError as exc:
		raw = exc.read().decode("utf-8", "replace")
		status = exc.code
	parsed = None
	try:
		parsed = json.loads(raw)
	except Exception:  # noqa: BLE001
		pass
	return {"http_status": status, "body": raw[:800], "json": parsed}


def _api_status_json(server: WsServer, method: str, path: str, body: dict[str, Any] | None = None) -> tuple[int, dict[str, Any]]:
	"""(status, json) pair over _api_call, with the HOD project prefix."""
	if path.startswith("/api/"):
		path = "/projects/hod" + path
	resp = _api_call(server, method, path, body)
	return resp["http_status"], (resp.get("json") or {})


def _tasks_api(server: WsServer) -> list[dict[str, Any]]:
	return _api_json(server, "/projects/hod/api/tasks")


def _task_api(server: WsServer, task_id: str) -> dict[str, Any]:
	found = next((t for t in _tasks_api(server) if t.get("id") == task_id), None)
	assert found is not None, f"task {task_id} missing from API list"
	return found


def _cli_explain(binary: Path, project_dir: Path, task_id: str, actor: str) -> dict[str, Any]:
	"""Read holder/state/lease back through the CLI (`task explain`)."""
	proc = subprocess.run(
		[str(binary), "task", "explain", task_id, "--actor", actor, "--json"],
		cwd=str(project_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=120,
	)
	assert proc.returncode == 0, f"task explain {task_id} failed: {_short(proc.stderr, 400)}"
	return json.loads(proc.stdout)


def _locked_snapshot(project_dir: Path) -> dict[str, str]:
	"""Hashes of the claim journal files (outside the task snapshot)."""
	out: dict[str, str] = {}
	for root_name in ("backlog/.locks", ".git/backlog.md/locks/claims"):
		base = project_dir / root_name
		if not base.is_dir():
			continue
		for path in sorted(base.rglob("*")):
			if path.is_file():
				out[root_name + "/" + path.relative_to(base).as_posix()] = hashlib.sha256(path.read_bytes()).hexdigest()
	return out


def _evidence_snapshot(project_dir: Path) -> dict[str, str]:
	"""Hashes of the evidence store files (outside the task snapshot)."""
	out: dict[str, str] = {}
	base = project_dir / "backlog" / ".evidence"
	if base.is_dir():
		for path in sorted(base.rglob("*")):
			if path.is_file():
				out["backlog/.evidence/" + path.relative_to(base).as_posix()] = hashlib.sha256(path.read_bytes()).hexdigest()
	return out


def _cli_task_list(binary: Path, project_dir: Path) -> list[dict[str, Any]]:
	"""Independent corpus read through the CLI (`task list --json`)."""
	proc = subprocess.run(
		[str(binary), "task", "list", "--json"],
		cwd=str(project_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=120,
	)
	assert proc.returncode == 0, f"task list failed: {_short(proc.stderr, 400)}"
	doc = json.loads(proc.stdout)
	return [t for t in doc.get("tasks") or []
		if not t.get("archived") and str(t.get("status") or "").lower() != "draft"]


def _cli_ids_by_status(binary: Path, project_dir: Path, status: str) -> list[str]:
	return sorted(
		t["id"] for t in _cli_task_list(binary, project_dir)
		if str(t.get("status") or "").lower() == status.lower()
	)


def _cli_ids_by_assignee(binary: Path, project_dir: Path, assignee: str) -> list[str]:
	return sorted(
		t["id"] for t in _cli_task_list(binary, project_dir)
		if any(str(a).strip().lower() == assignee.strip().lower() for a in t.get("assignees") or [])
	)


def _cli_ids_by_priority(binary: Path, project_dir: Path, priority: str) -> list[str]:
	out = []
	for t in _cli_task_list(binary, project_dir):
		stored = str(t.get("priority") or "").strip()
		if priority == "no-priority":
			if not stored:
				out.append(t["id"])
		elif stored.lower() == priority.lower():
			out.append(t["id"])
	return sorted(out)


def statistics_dump(server: WsServer, binary: Path, master: Path, id_map: dict[str, Any]) -> dict[str, Any]:
	"""Pristine statistics state: the served summary and collections
	next to the independent CLI reads of the same corpus."""
	hod_dir = master / id_map["projects"]["HOD"]["dir"]
	summary = _api_json(server, "/api/work/statistics?actor=Ilargia")
	by_status = _api_json(server, "/api/work/statistics/collection?actor=Ilargia&status=Pendiente")
	by_assignee = _api_json(server, "/api/work/statistics/collection?actor=Ilargia&assignee=Ilargia")
	by_priority = _api_json(server, "/api/work/statistics/collection?actor=Ilargia&priority=Alta")
	attention = _api_json(server, "/api/work/statistics/collection?actor=Ilargia&attention=true")

	def ids(doc: dict[str, Any]) -> list[str]:
		return [item.get("taskId") for item in doc.get("items") or []]

	return {
		"summary": {
			"total": summary.get("total"),
			"coverageStatus": summary.get("coverageStatus"),
			"partial": summary.get("partial"),
			"statuses": summary.get("statuses"),
			"priorities": summary.get("priorities"),
			"assignees": summary.get("assignees"),
			"attention": summary.get("attention"),
		},
		"collections": {
			"status_pendiente": {"total": by_status.get("total"), "ids": ids(by_status)},
			"assignee_ilargia": {"total": by_assignee.get("total"), "ids": ids(by_assignee)},
			"priority_alta": {"total": by_priority.get("total"), "ids": ids(by_priority)},
			"attention": {"total": attention.get("total"), "ids": ids(attention)},
		},
		"cli_independent": {
			"status_pendiente_ids": _cli_ids_by_status(binary, hod_dir, "Pendiente"),
			"assignee_ilargia_ids": _cli_ids_by_assignee(binary, hod_dir, "Ilargia"),
			"priority_alta_ids": _cli_ids_by_priority(binary, hod_dir, "Alta"),
		},
	}


def run_journeys(browser: Any, server: WsServer, binary: Path, workspace_copy: Path,
				 id_map: dict[str, Any]) -> dict[str, Any]:
	"""Real R9-24 journeys: open an indicator, compare the explained
	collection (IDs and totals) against an independent CLI read,
	and come back keeping scope and origin filters. Zero data and
	incomplete coverage are exercised for real (empty project and
	scope mismatch), and navigation writes nothing to disk."""
	results: dict[str, Any] = {}
	hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]

	context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
								  timezone_id="Europe/Madrid", color_scheme="light")
	context.add_init_script(
		"try { localStorage.setItem('hodei.studioNavigation', 'on'); "
		"localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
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
			for testid, action in (("studio-task-panel", "escape"),):
				try:
					if page.locator(f'[data-testid="{testid}"]').count() > 0:
						if action == "escape":
							page.keyboard.press("Escape")
						page.wait_for_timeout(300)
				except Exception:  # noqa: BLE001
					pass

	def goto_stats(project: str = "hod") -> None:
		page.goto(server.address + f"/projects/{project}/statistics")
		page.wait_for_selector('[data-testid="studio-stats-status-card"]', timeout=30000)
		page.wait_for_function(
			"() => document.querySelectorAll('[data-testid=\"studio-stats-status-card\"]').length >= 3",
			timeout=30000,
		)
		page.wait_for_timeout(500)

	def status_counts() -> list[str]:
		return page.evaluate(
			"() => Array.from(document.querySelectorAll('[data-testid=\"studio-stats-status-count\"]')).map(e => e.textContent.trim())"
		)

	def collection_ids() -> list[str]:
		return page.evaluate(
			"() => Array.from(document.querySelectorAll('[data-testid=\"studio-stats-collection-item\"]')).map(e => e.getAttribute('data-task'))"
		)

	def chips() -> dict[str, str]:
		return {
			"project": page.locator('[data-testid="studio-stats-chip-project"]').inner_text().strip(),
			"actor": page.locator('[data-testid="studio-stats-chip-actor"]').inner_text().strip(),
			"origin": page.locator('[data-testid="studio-stats-chip-origin"]').inner_text().strip(),
			"total": page.locator('[data-testid="studio-stats-chip-total"]').inner_text().strip(),
		}

	def journey_carga_equipo() -> dict[str, Any]:
		tree_before = _tree_snapshot_workspace(workspace_copy)
		goto_stats()
		assert status_counts() == ["4", "3", "3"], status_counts()
		page.locator('[data-testid="studio-stats-assignee-row"][data-assignee="Ilargia"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-stats-collection-item"]', timeout=20000)
		page.wait_for_timeout(500)
		seen_chips = chips()
		seen_ids = collection_ids()
		cli_ids = _cli_ids_by_assignee(binary, hod_dir, "Ilargia")
		api = _api_json(server, "/api/work/statistics/collection?actor=Ilargia&assignee=Ilargia")
		api_ids = [item.get("taskId") for item in api.get("items") or []]
		summary = _api_json(server, "/api/work/statistics?actor=Ilargia")
		bucket = next(b for b in summary["assignees"] if b["key"] == "Ilargia")
		reasons = page.evaluate(
			"() => Array.from(document.querySelectorAll('[data-testid=\"studio-stats-collection-reason\"]')).map(e => e.textContent.trim())"
		)
		tree_after = _tree_snapshot_workspace(workspace_copy)
		assert sorted(seen_ids) == cli_ids, (seen_ids, cli_ids)
		assert sorted(api_ids) == cli_ids and api.get("total") == len(cli_ids), (api_ids, cli_ids)
		assert bucket["count"] == len(cli_ids) == 3, bucket
		assert seen_chips["origin"] == "Responsable: Ilargia", seen_chips
		assert seen_chips["actor"] == "Actor: Ilargia", seen_chips
		assert "Hodei Boards" in seen_chips["project"], seen_chips
		assert seen_chips["total"] == "3 tareas", seen_chips
		assert reasons and all(r == "Responsable: Ilargia" for r in reasons), reasons
		assert _changed_keys(tree_before, tree_after) == [], _changed_keys(tree_before, tree_after)
		return {"collection_ids": seen_ids, "cli_ids": cli_ids, "api_ids": api_ids,
				"summary_bucket_count": bucket["count"], "chips": seen_chips,
				"reasons": reasons, "tree_changed": []}

	def journey_bloqueo() -> dict[str, Any]:
		tree_before = _tree_snapshot_workspace(workspace_copy)
		goto_stats()
		page.wait_for_selector('[data-testid="studio-stats-attention-row"][data-task="HOD-104.1"]', timeout=20000)
		page.locator('[data-testid="studio-stats-blocker-chip"][data-blocker="HOD-101"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-stats-collection-item"]', timeout=20000)
		page.wait_for_timeout(500)
		seen_ids = collection_ids()
		seen_chips = chips()
		cli_tasks = {t["id"]: t for t in _cli_task_list(binary, hod_dir)}
		deps = cli_tasks["HOD-104.1"].get("dependencies") or []
		blocker_status = cli_tasks["HOD-101"].get("status")
		reasons = page.evaluate(
			"() => Array.from(document.querySelectorAll('[data-testid=\"studio-stats-collection-reason\"]')).map(e => e.textContent.trim())"
		)
		api = _api_json(server, "/api/work/statistics/collection?actor=Ilargia&task=HOD-104.1")
		api_ids = [item.get("taskId") for item in api.get("items") or []]
		tree_after = _tree_snapshot_workspace(workspace_copy)
		assert "HOD-101" in deps, deps
		assert blocker_status == "Pendiente", blocker_status
		assert seen_ids == ["HOD-104.1", "HOD-101"], seen_ids
		assert api_ids == seen_ids and api.get("total") == 2, api_ids
		assert seen_chips["origin"] == "Bloqueos de HOD-104.1", seen_chips
		assert any("Bloquea a HOD-104.1" in r for r in reasons), reasons
		assert _changed_keys(tree_before, tree_after) == [], _changed_keys(tree_before, tree_after)
		return {"collection_ids": seen_ids, "cli_dependencies_hod104_1": deps,
				"cli_blocker_status": blocker_status, "chips": seen_chips,
				"reasons": reasons, "tree_changed": []}

	def journey_volver() -> dict[str, Any]:
		goto_stats()
		page.locator('[data-testid="studio-stats-assignee-row"][data-assignee="Ilargia"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-stats-collection-item"]', timeout=20000)
		page.wait_for_timeout(400)
		first_ids = collection_ids()
		first_chips = chips()
		page.locator('[data-testid="studio-stats-back"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-stats-status-card"]', timeout=20000)
		assert page.locator('[data-testid="studio-stats-collection"]').count() == 0
		assert status_counts() == ["4", "3", "3"], status_counts()
		counts_after_back = status_counts()
		# Reopening the same indicator re-serves the same origin
		# filters and ids after the return.
		page.locator('[data-testid="studio-stats-assignee-row"][data-assignee="Ilargia"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-stats-collection-item"]', timeout=20000)
		page.wait_for_timeout(400)
		assert collection_ids() == first_ids, (collection_ids(), first_ids)
		assert chips() == first_chips, (chips(), first_chips)
		page.locator('[data-testid="studio-stats-back"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-stats-status-card"]', timeout=20000)
		# A status indicator from the restored summary resolves to
		# the independent CLI set for that status.
		page.locator('[data-testid="studio-stats-status-card"][data-status="Pendiente"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-stats-collection-item"]', timeout=20000)
		page.wait_for_timeout(400)
		cli_ids = _cli_ids_by_status(binary, hod_dir, "Pendiente")
		assert sorted(collection_ids()) == cli_ids, (collection_ids(), cli_ids)
		assert chips()["origin"] == "Estado: Pendiente", chips()
		return {"first_ids": first_ids, "status_pendiente_cli_ids": cli_ids,
				"counts_after_back": counts_after_back}

	def journey_cero_datos() -> dict[str, Any]:
		goto_stats("vac")
		page.wait_for_function(
			"() => Array.from(document.querySelectorAll('[data-testid=\"studio-stats-status-count\"]')).every(e => e.textContent.trim() === '0')",
			timeout=30000,
		)
		counts = status_counts()
		widths = page.evaluate(
			"() => Array.from(document.querySelectorAll('[data-testid=\"studio-stats-status-card\"] [data-testid=\"studio-stats-track\"] > div')).map(e => e.style.width)"
		)
		body_text = page.evaluate("() => document.querySelector('[data-testid=\"studio-statistics\"]').textContent")
		assert counts == ["0", "0", "0"], counts
		assert all(w == "0%" for w in widths), widths
		assert "NaN" not in body_text and "Infinity" not in body_text, body_text[:300]
		assert page.locator('[data-testid="studio-stats-assignees-empty"]').count() == 1
		page.locator('[data-testid="studio-stats-status-card"]').first.click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-stats-collection-empty"]', timeout=20000)
		assert chips()["total"] == "0 tareas", chips()
		page.locator('[data-testid="studio-stats-back"]').click(timeout=10000)
		page.wait_for_selector('[data-testid="studio-stats-status-card"]', timeout=20000)
		return {"counts": counts, "track_widths": widths, "no_nan": True,
				"empty_collection_shown": True}

	def journey_cobertura() -> dict[str, Any]:
		summary = _api_json(server, "/api/work/statistics?actor=Ilargia")
		original_scope = summary.get("scope") or {}
		goto_stats()
		assert status_counts() == ["4", "3", "3"], status_counts()
		page.evaluate(
			"""async (scope) => {
			  const r = await fetch('/projects/hod/api/work/scope', {method: 'POST', headers: {'Content-Type': 'application/json'},
			    body: JSON.stringify({scope: {account: 'local', sourceId: 'foreign-source', projectId: 'foreign-project'}})});
			  return r.status;
			}""",
			original_scope,
		)
		page.reload()
		page.wait_for_selector('[data-testid="studio-stats-coverage"]', timeout=30000)
		banner = page.locator('[data-testid="studio-stats-coverage"]').inner_text()
		banner_visible = "Cobertura incompleta" in banner
		cards_with_counts = page.locator('[data-testid="studio-stats-status-card"]').count()
		restore_status = page.evaluate(
			"""async (scope) => {
			  const r = await fetch('/projects/hod/api/work/scope', {method: 'POST', headers: {'Content-Type': 'application/json'},
			    body: JSON.stringify({scope})});
			  return r.status;
			}""",
			original_scope,
		)
		assert banner_visible, banner
		assert cards_with_counts == 0, cards_with_counts
		goto_stats()
		assert status_counts() == ["4", "3", "3"], status_counts()
		return {"banner": banner.strip()[:160], "cards_in_unknown_state": cards_with_counts,
				"restore_scope_status": restore_status, "counts_after_restore": status_counts()}

	def journey_movil() -> dict[str, Any]:
		mctx = browser.new_context(viewport={"width": 390, "height": 844}, locale="en-US",
								   timezone_id="Europe/Madrid", color_scheme="light")
		mctx.add_init_script(
			"try { localStorage.setItem('hodei.studioNavigation', 'on'); "
			"localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
		)
		mpage = mctx.new_page()
		try:
			mpage.goto(server.address + "/projects/hod/statistics")
			mpage.wait_for_selector('[data-testid="studio-stats-status-card"]', timeout=30000)
			mpage.wait_for_timeout(500)
			overflow = mpage.evaluate("() => document.documentElement.scrollWidth <= window.innerWidth + 1")
			card_box = mpage.locator('[data-testid="studio-stats-status-card"]').first.bounding_box()
			assert overflow, "horizontal overflow at 390px"
			assert card_box and card_box["x"] >= 0 and card_box["x"] + card_box["width"] <= 390, card_box
			return {"no_horizontal_overflow": overflow, "first_card_box": card_box}
		finally:
			mctx.close()

	def journey_clasico() -> dict[str, Any]:
		goto_stats()
		page.evaluate(
			"localStorage.setItem('hodei.studioNavigation', 'false');"
			" window.dispatchEvent(new CustomEvent('hodei-studio-navigation-changed', {detail: false}))"
		)
		page.wait_for_function(
			"() => (document.body.innerText || '').includes('Total tasks')",
			timeout=20000,
		)
		classic = page.evaluate("() => (document.body.innerText || '').includes('Total tasks')")
		studio_gone = page.locator('[data-testid="studio-statistics"]').count() == 0
		page.evaluate(
			"localStorage.setItem('hodei.studioNavigation', 'on');"
			" window.dispatchEvent(new CustomEvent('hodei-studio-navigation-changed', {detail: true}))"
		)
		page.wait_for_selector('[data-testid="studio-statistics"]', timeout=20000)
		assert classic and studio_gone, (classic, studio_gone)
		return {"classic_statistics_total_tasks": bool(classic), "studio_page_gone_when_off": studio_gone}

	record("carga_por_equipo_coleccion", journey_carga_equipo)
	record("bloqueo_coleccion_explicada", journey_bloqueo)
	record("volver_mantiene_ambito_y_filtros", journey_volver)
	record("cero_datos_sin_dividir_por_cero", journey_cero_datos)
	record("cobertura_incompleta_no_es_cero", journey_cobertura)
	record("movil_stats", journey_movil)
	record("clasico_estadisticas", journey_clasico)
	context.close()
	results["_page_errors"] = page_errors
	return results


def api_negatives(server: WsServer, binary: Path, workspace_copy: Path, id_map: dict[str, Any]) -> dict[str, Any]:
	"""API negatives for R9-24: missing actor is a clean 400, an
	empty assignee serves a true zero collection (finite shares,
	no NaN), the empty project serves zeros without dividing by
	zero, and a scope mismatch declares unknown coverage with null
	totals — incomplete is never counted as zero. Server state
	only; the disk tree is not asserted here."""
	hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
	out: dict[str, Any] = {}

	status, _ = _api_status_json(server, "GET", "/api/work/statistics")
	out["summary_without_actor_status"] = status
	assert status == 400, out

	status, _ = _api_status_json(server, "GET", "/api/work/statistics/collection?status=Pendiente")
	out["collection_without_actor_status"] = status
	assert status == 400, out

	raw_summary = _api_call(server, "GET", "/projects/hod/api/work/statistics?actor=Ilargia")
	summary = raw_summary.get("json") or {}
	out["summary"] = {
		"status": raw_summary.get("http_status"),
		"total": summary.get("total"),
		"coverageStatus": summary.get("coverageStatus"),
		"statuses": [(b.get("key"), b.get("count")) for b in summary.get("statuses") or []],
		"assignee_ilargia": next((b.get("count") for b in summary.get("assignees") or [] if b.get("key") == "Ilargia"), None),
		"raw_has_nan_or_infinity": ("NaN" in (raw_summary.get("body") or "")) or ("Infinity" in (raw_summary.get("body") or "")),
	}
	assert raw_summary.get("http_status") == 200, raw_summary
	assert summary.get("total") == 10 and summary.get("coverageStatus") == "complete", summary
	assert not out["summary"]["raw_has_nan_or_infinity"], out["summary"]
	cli_status_ids = _cli_ids_by_status(binary, hod_dir, "Pendiente")
	bucket = next(b for b in summary["statuses"] if b.get("key") == "Pendiente")
	assert bucket.get("count") == len(cli_status_ids) == 4, (bucket, cli_status_ids)
	out["status_pendiente"] = {"summary_count": bucket.get("count"), "cli_ids": cli_status_ids}

	_, collection = _api_status_json(server, "GET", "/api/work/statistics/collection?actor=Ilargia&status=Pendiente")
	collection_ids = [item.get("taskId") for item in collection.get("items") or []]
	out["status_collection_ids"] = collection_ids
	assert sorted(collection_ids) == cli_status_ids, (collection_ids, cli_status_ids)
	assert collection.get("total") == len(cli_status_ids) == bucket.get("count"), collection

	_, empty_collection = _api_status_json(
		server, "GET", "/api/work/statistics/collection?actor=Ilargia&assignee=__sin_datos__")
	out["empty_assignee_collection"] = {
		"total": empty_collection.get("total"),
		"coverageStatus": empty_collection.get("coverageStatus"),
		"items": empty_collection.get("items"),
	}
	assert empty_collection.get("total") == 0 and empty_collection.get("coverageStatus") == "complete", empty_collection
	assert empty_collection.get("items") == [], empty_collection

	# Empty project: true zeros, finite shares, no error.
	st_vac, vac = _api_status_json(server, "GET", "/projects/vac/api/work/statistics?actor=Ilargia")
	out["vac_summary"] = {
		"status": st_vac, "total": vac.get("total"),
		"coverageStatus": vac.get("coverageStatus"),
		"status_counts": [(b.get("key"), b.get("count"), b.get("sharePercent")) for b in vac.get("statuses") or []],
	}
	assert st_vac == 200 and vac.get("total") == 0, vac
	assert all(b.get("sharePercent") == 0.0 for b in vac.get("statuses") or []), vac
	assert vac.get("attention") == [], vac

	# Coverage unknown: claim a foreign shell scope, read, restore.
	original_scope = summary.get("scope") or {}
	st_scope, _ = _api_status_json(server, "POST", "/api/work/scope",
		{"scope": {"account": "local", "sourceId": "foreign-source", "projectId": "foreign-project"}})
	assert st_scope == 200, st_scope
	_, unknown_summary = _api_status_json(server, "GET", "/api/work/statistics?actor=Ilargia")
	_, unknown_collection = _api_status_json(
		server, "GET", "/api/work/statistics/collection?actor=Ilargia&assignee=Ilargia")
	out["unknown_coverage"] = {
		"summary_total": unknown_summary.get("total"),
		"summary_coverage": unknown_summary.get("coverageStatus"),
		"summary_partial": unknown_summary.get("partial"),
		"collection_total": unknown_collection.get("total"),
		"collection_coverage": unknown_collection.get("coverageStatus"),
		"collection_items": unknown_collection.get("items"),
	}
	assert unknown_summary.get("total") is None and unknown_summary.get("coverageStatus") == "unknown", unknown_summary
	assert unknown_summary.get("partial") is True, unknown_summary
	assert unknown_collection.get("total") is None and unknown_collection.get("items") == [], unknown_collection
	st_restore, _ = _api_status_json(server, "POST", "/api/work/scope", {"scope": original_scope})
	assert st_restore == 200, st_restore
	_, restored = _api_status_json(server, "GET", "/api/work/statistics?actor=Ilargia")
	assert restored.get("total") == 10, restored

	checks = {
		"summary_without_actor_400": out["summary_without_actor_status"] == 400,
		"collection_without_actor_400": out["collection_without_actor_status"] == 400,
		"summary_total_10_complete": summary.get("total") == 10 and summary.get("coverageStatus") == "complete",
		"summary_raw_finite": not out["summary"]["raw_has_nan_or_infinity"],
		"status_bucket_matches_cli": bucket.get("count") == len(cli_status_ids) == 4,
		"status_collection_matches_cli": sorted(collection_ids) == cli_status_ids,
		"empty_assignee_true_zero": empty_collection.get("total") == 0 and empty_collection.get("items") == [],
		"vac_project_zero_finite_shares": vac.get("total") == 0 and all(
			b.get("sharePercent") == 0.0 for b in vac.get("statuses") or []),
		"unknown_coverage_null_not_zero": unknown_summary.get("total") is None
			and unknown_summary.get("coverageStatus") == "unknown" and unknown_summary.get("partial") is True,
		"unknown_collection_null_not_zero": unknown_collection.get("total") is None
			and unknown_collection.get("items") == [],
		"scope_restored_total_10": restored.get("total") == 10,
	}
	return {"checks": checks, "detail": out}


EXCEPTIONS = [
	"Region entregada (AC5): recorte de contenido x=[234,W) escritorio / x=[0,W) movil, y=[0,H) en las tres filas R9-24 (stats en Visual.csv y Recorridos.csv). El rail (R9-02) queda fuera; el topbar compartido (R9-03) entra en el recorte y su residuo vive en el resto medido.",
	"Etiquetas de estado (dato servido, no presentacion): las tarjetas pintan los estados configurados servidos por Rust («Pendiente», «En curso», «Terminada») donde el prototipo pinta su vocabulario local («Por hacer», «En curso», «Hecho»). Los conteos 4/3/3 y las barras coinciden; la diferencia de glifo vive en los slices de tarjeta y se mide por slice.",
	"Atencion (dato del corpus Rust, no presentacion): el prototipo deriva la fila de dependencias cruzadas de la semilla (HOD-101 espera a ND-101; HOD-102 espera a PK-101), que el constructor de semilla Rust no puede importar como dependencia de un solo proyecto (quedan registradas como enlaces entre proyectos en el id-map). El motor Rust sirve la atencion derivable del corpus autorizado del proyecto activo: HOD-103 (pregunta sin respuesta), HOD-104 (reserva de Ada) y HOD-104.1 (espera a HOD-101). Rust conserva la autoridad: el coste vive en los slices atencion_* y en el resto. Las filas de atencion (attention_row_1/2/3) quedan fuera de las claves de borde en TODOS los tamanos, no solo en movil (STATS_EDGE_KEYS no incluye ninguna fila de atencion en escritorio ni en movil); en escritorio la exclusion es inocua (dy=0,0 medido en las tres filas) y en movil la altura de cada fila depende del contenido servido (chips y titulo envuelven distinto que los del prototipo), asi que su coste se mide en los slices.",
	"Vincular (contrato): el boton Vincular de cada fila de atencion abre la ficha real de la tarea, donde las dependencias se editan con el contrato real; no se simula el dialogo local del prototipo (ese dialogo es alcance de R9-09). La navegacion a bloqueos se ejerce con los chips de bloqueador de cada fila.",
	"Suelo del rasterizador del kit (medido sin candidato, kit frente a prototipo local en este Chromium; ver same_rasterizer_kit_vs_local): se publica por tamano en el recibo. Si en algun tamano el suelo solo ya supera el presupuesto del 1 %, la diferencia se descompone por slices y este suelo es su causa medida, no presentacion del candidato.",
	"Residuo de iconos (presentacion): el trazo de los iconos inline del candidato frente a los glifos del kit puede dejar residuo en chips y botones con icono; se aisla por slice y, si supera el presupuesto, se propone excepcion acotada con la causa medida (presentacion, no dato).",
]

NOT_RUN = [
	"Lector de pantalla real sobre la superficie: no ejecutado (sin lector en el arnes); la estructura (landmarks, aria-label de indicadores y barras, region de coleccion) se ejercita por DOM en los recorridos.",
	"Pintura del anillo de foco: el foco y la navegacion por teclado no se asertan en pixeles; los controles ejercitados reciben foco real en los recorridos sin verificar el anillo pintado.",
	"Perfil hosted gated en navegador: este arnes sirve el perfil local, asi que el recorrido de navegador hosted no se ejecuta; las ramas hosted de GET /api/work/statistics y de su coleccion componen el mismo nucleo autorizado sobre el corpus visible del principal (mismo patron que GET /api/work/next en HDB-324) y no se afirma recorrido de navegador hosted.",
	"Correccion independiente del cotejo numerico: pendiente (revisor distinto del implementador); el arnes deja el metodo y el recibo para esa lectura.",
]

RISKS = [
	"La definicion de corpus es unica por construccion: el resumen y cada coleccion se calculan en Rust sobre la misma porcion autorizada (sin borradores), asi que el total de un indicador y el cardinal de su coleccion coinciden por construccion y el recorrido lo re-verifica contra lectura CLI independiente.",
	"Cero y desconocido son estados distintos por contrato: corpus vacio sirve total 0 con shares 0.0 (sin division por cero, ejercido en UI y API sobre el proyecto vacio de laboratorio); cobertura desconocida (ambito ajeno) sirve total null y la UI lo declara incompleto sin dibujar ceros (ejercido en UI y API).",
	"Las dependencias entre proyectos no entran en el corpus de un proyecto: un bloqueo cruzado real no se deriva en la pagina de un solo proyecto (la vista de cartera multiproyecto, GET /api/work/portfolio, si resuelve el cierre transitivo entre fuentes autorizadas); la pagina declara los bloqueos servidos de su ambito.",
	"La seleccion de actor es contexto de coordinacion para las razones de reserva ajena: en local el ?actor= nombra al principal consultado y en hosted el servidor lo sustituye por el principal verificado; ningun agregado concede permiso.",
	"Las barras dibujan el sharePercent servido por Rust (division unica count*100/total); un redondeo de presentacion del servidor no puede producir NaN porque el cero se sirve como 0.0 explicito.",
]

def default_binary() -> Path | None:
	return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
	raw = git_text(["status", "--porcelain"])
	lines = [line for line in raw.splitlines() if "compat/evidence/hdb-325" not in line]
	return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
	binary = args.binary or default_binary()
	kit_root: Path = args.kit
	if not binary or not Path(binary).is_file():
		print("HDB325 BLOCKED: release binary not found (build it or pass --binary)")
		return 2
	if not (kit_root / "SHA256SUMS").is_file():
		print(f"HDB325 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
		return 2
	try:
		from playwright.sync_api import sync_playwright  # noqa: F401
	except Exception as exc:  # noqa: BLE001
		print(f"HDB325 BLOCKED: playwright unavailable: {exc}")
		return 2

	integrity_failures: list[str] = []
	out_dir: Path = args.out
	out_dir.mkdir(parents=True, exist_ok=True)
	work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb325-"))
	receipt: dict[str, Any] = {
		"tarea": "HDB-325",
		"alcance": "R9-24 Navegar desde métricas a la colección explicada (página Estadísticas Studio: totales por estado, barras de responsable y prioridad y trabajo que requiere atención servidos por GET /api/work/statistics; cada indicador abre la colección explicada de GET /api/work/statistics/collection con los IDs concretos y el motivo servido de pertenencia, volviendo con ámbito y filtros de origen visibles) sobre work_experience/queries.rs y el motor de experiencia",
		"metodo": {
			"regions": "stats content crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded; shared topbar R9-03 inside the crop)",
			"bands": "stats: cabecera_estados/carga_y_prioridad/atencion, cut at DOM landmarks measured on the locally rendered prototype",
			"pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
			"edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is STATS_EDGE_KEYS only",
			"flats": "median RGB patches within +/-5 per channel at landmark-derived points",
			"journeys": "real mouse travel in Playwright over the workspace lab copy: open the Ilargia workload indicator and the HOD-104.1 blocker, compare collection IDs and totals against an independent CLI read (task list --json filtered by assignee/status/dependencies) and the summary buckets, return keeping project/actor chips and reopen; zero data over a real empty VAC project (0 counts, 0% tracks, no NaN, empty collection) in UI and API; incomplete coverage by claiming a foreign shell scope (UI banner with no affirming cards, API total null + coverage unknown) and restoring; disk tree byte-identical across navigation; mobile overflow check; classic-frame control renders the classic Statistics page",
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
	seed_note = ""
	doc_dump: dict[str, Any] = {}
	try:
		visual_rows, manifest = load_visual(kit_root)
		kit_check = verify_references(kit_root, manifest)
		manifest_doc = {
			"visual_rows": len(visual_rows),
			"unique_references": len(manifest),
			"r9_24_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-24"),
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
		vac_dir = master / "project-vac"
		vac_dir.mkdir(parents=True, exist_ok=True)
		_run_cli(Path(binary), vac_dir, ["init", "--defaults", "--no-git", "--task-prefix", "VAC", "VacíoStats"])
		ws_lines.append("  vac: {path: project-vac}")
		(master / "backlog-workspace.yml").write_text("\n".join(ws_lines) + "\n", encoding="utf-8")
		expected_counts = {"Pendiente": 4, "En curso": 3, "Terminada": 3}
		counts_ok = id_map["board_counts_hod"] == expected_counts
		if not counts_ok:
			integrity_failures.append(f"HOD board counts {id_map['board_counts_hod']} != 4/3/3")
		seed_note = "sin ajuste de semilla para R9-24: el constructor compartido ya importa las 10 tareas HOD del tablero, la pregunta abierta de HOD-103, el claim de HOD-104 (Ada) y la dependencia HOD-104.1 -> HOD-101; las dependencias cruzadas del prototipo (HOD-101 -> ND-101) no tienen almacen unico y no se importan (ver excepciones). Se crea ademas el proyecto vacio VAC para el negativo de cero datos"
		receipt["seed"] = {
			"projects": id_map["projects"],
			"board_counts_hod": id_map["board_counts_hod"],
			"board_counts_ok": counts_ok,
			"seed_note": seed_note,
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
				doc_dump = statistics_dump(server1, Path(binary), master, id_map)
				journeys = run_journeys(browser, server1, Path(binary), copy1, id_map)
				negatives_api = api_negatives(server1, Path(binary), copy1, id_map)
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
		if not all(d["ok"] for d in determinism) or len(determinism) != 3:
			integrity_failures.append(f"run1/run2 determinism diverged: {determinism}")
		receipt["visual"]["determinism"] = determinism
		receipt["visual"]["element_slices_run1"] = {
			f'{case["state"]}-{case["width"]}': case.get("element_slices")
			for case in run1_cases
		}
		receipt["journeys"] = journeys
		receipt["statistics_dump"] = doc_dump
		receipt["negatives_api"] = negatives_api
		receipt["seed_cli"] = {"run1": {k: cli_run1.get(k) for k in ("checked", "mismatches") if k in cli_run1},
		                       "run2": {k: cli_run2.get(k) for k in ("checked", "mismatches") if k in cli_run2}}
		journey_failures = [name for name, entry in journeys.items()
		                    if not name.startswith("_") and entry.get("result") != "PASS"]
		if journey_failures:
			integrity_failures.append(f"journey failures: {journey_failures}")
		if journeys.get("_page_errors"):
			integrity_failures.append(f"page errors during journeys: {journeys['_page_errors']}")
		neg_checks = (negatives_api or {}).get("checks") or {}
		if not neg_checks or not all(neg_checks.values()):
			integrity_failures.append(f"api negatives checks failed: {neg_checks}")
		receipt["exceptions"] = EXCEPTIONS
		receipt["not_run"] = NOT_RUN
		receipt["risks"] = RISKS
		product_pass = bool(
			counts_ok
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run1_cases)
			and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2_cases)
			and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
			and not journey_failures
		)
		receipt["verdict"] = "PASS" if product_pass else "FAIL"
		receipt["verdict_detail"] = (
			"stats region within R9-24 tolerances and journeys pass"
			if product_pass else
			"the stats region diverges from Studio or a journey failed; see visual cases, journeys and exceptions (excess decomposed in element_slices)"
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
		print(f"HDB325 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
	print(f"HDB325 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
	print(f"HDB325 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
	print(f"HDB325 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
	if integrity_failures:
		return 1
	if args.strict_product and receipt.get("verdict") != "PASS":
		return 1
	return 0


def self_test() -> int:
	"""Offline negatives: forged receipt, substituted reference, region drift, slices."""
	failures: list[str] = []

	def expect(name: str, ok: bool, detail: str = "") -> None:
		print(f"HDB325-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
		if not ok:
			failures.append(name)

	genuine = {"tarea": "HDB-325", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
	genuine["receipt_sha256"] = receipt_digest(genuine)
	ok_genuine, _ = verify_receipt_object(genuine)
	expect("genuine-receipt-verifies", ok_genuine)
	ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
	expect("forged-receipt-detected", not ok_forged, detail)
	with tempfile.TemporaryDirectory(prefix="hdb325-selftest-") as tmp:
		root = Path(tmp)
		rel = "referencia/pantallas/stats-1440.png"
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

		with tempfile.TemporaryDirectory(prefix="hdb325-region-") as tmp:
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
			ok_same = region_compare325(ref_p, same_p, (0, 0, 400, 200), "stats")
			ok_shift = region_compare325(ref_p, shifted_p, (0, 0, 400, 200), "stats")
			expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
			expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
			sliced = base.copy()
			sliced[20:40, 20:60] = (255, 255, 255)
			sliced_p = Path(tmp) / "sliced.png"
			Image.fromarray(sliced).save(sliced_p)
			empty_land = {"title": {"x": 20, "y": 20, "w": 40, "h": 20}}
			proto_land = dict(empty_land)
			cand_land = dict(empty_land)
			ok_sliced = region_compare325(ref_p, sliced_p, (0, 0, 400, 200), "stats", None, proto_land, cand_land)
			slices = ok_sliced.get("element_slices") or {}
			groups = slices.get("groups") or {}
			expect("element-slices-title", groups.get("titulo", {}).get("pixels_over") == 800, str(groups.get("titulo", {}).get("pixels_over")))
			expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
			       f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
	except ImportError as exc:
		print(f"HDB325-SELFTEST region-comparator: BLOCKED {exc}")
		failures.append("region-comparator-blocked")
	if failures:
		print(f"HDB325-SELFTEST result: FAIL failures={','.join(failures)}")
		return 1
	print("HDB325-SELFTEST result: PASS")
	return 0


def verify_mode(receipt_path: Path) -> int:
	try:
		receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
	except Exception as exc:  # noqa: BLE001
		print(f"HDB325-VERIFY FAIL: cannot read receipt: {exc}")
		return 1
	ok, detail = verify_receipt_object(receipt)
	print(f"HDB325-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
	if not ok:
		return 1
	manifest_path = receipt_path.parent / "reference-manifest.json"
	if manifest_path.is_file():
		manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
		expected = receipt.get("kit", {}).get("unique_references")
		actual_count = manifest.get("unique_references")
		digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
		print(f"HDB325-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
		if actual_count != expected or not digest_ok:
			return 1
	print(f"HDB325-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
	return 0


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description="R9-24 statistics harness and receipt (HDB-325).")
	parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
	parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB325_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
	parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence/hdb-325")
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
