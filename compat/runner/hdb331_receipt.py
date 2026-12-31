#!/usr/bin/env python3
"""R9-19 JSON console harness and receipt (HDB-331).

Extends the R9 harness family (``hdb330_receipt.py`` and its
ancestors): the same kit reference verification, seed builder and
isolation discipline, plus the delivered R9-19 surface — the
Consola JSON tab of the Agentes Studio page, served by Rust over
the existing local API and the declarative contracts of
``sdk/client.ts`` (HDB-241 console transport, HDB-228 contracts),
with no new sandbox and no client-side code evaluation. Writes
execute only after the explicit confirmation step, once, through
the same routes the rest of Studio uses; previews and reads never
mutate. Code Mode is exposed only when the executor environment
probe (``GET /api/code-mode/environment``, the same
``check_environment`` gate the team worker applies) reports ready.

Journeys run real mouse travel as Ilargia over the workspace lab
copy: create a task from the agent CLI and open it in the GUI;
create and edit through the console (pending confirmation writes
nothing; confirming applies once) and re-read the edit through
the SDK and the CLI; read and preview without confirmation; prove
invalid JSON, invalid input, unknown operations, unadmitted
parameters and the read-only profile write nothing; prove the
Code Mode environment matches the real executor probe (worker
ping) and that, with the runtime absent from PATH, the console
declares Code Mode unexposed while declarative reads keep working
— nothing is substituted by local execution. Frontmatter on disk
is the independent oracle for every write.

Exit-code contract (no false successes), mirroring HDB-330:

- ``0`` — harness integrity holds (references verify, seed/CLI
  agrees, both capture runs agree, journeys executed, negatives
  detected). The product verdict lives in the receipt;
  ``--strict-product`` also exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered region (AC5 tolerances apply only inside it): the
console state uses the content crop ``x=[234,W)`` desktop /
``x=[0,W)`` mobile, ``y=[0,H)`` (rail R9-02 excluded), for the
three R9-19 rows of ``Visual.csv``/``Recorridos.csv``.

Capture determinism: both capture runs execute the pristine seed
at the same workdir path. The shared seed archives numbering
placeholders (``R9-01 placeholder N``) that the prototype seed
does not have; the harness removes those placeholder files from
the lab copy only (declared in ``seed.placeholder_alignment``)
before capturing, exactly as in HDB-330.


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

STATES = ["console"]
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
	contract_bottom = _rect_bottom(landmarks.get("contract_box"), box_bottom)
	content_bottom = max(box_bottom, contract_bottom)
	box_top = int(round(float(landmarks.get("box", {}).get("y", 0)))) if landmarks.get("box") else 0
	return [
		("cabecera", 0, box_top),
		("editor_contrato", box_top, content_bottom),
		("resto", content_bottom, height),
	]


def flat_points(state: str, landmarks: dict[str, Any], width: int, height: int) -> dict[str, tuple[float, float]]:
	"""Flat-color sample points derived from measured prototype rects."""
	points: dict[str, tuple[float, float]] = {}
	box = landmarks.get("box")
	if box:
		points["box_paper"] = (box["x"] + box["w"] - 30.0, box["y"] + 12.0)
	run_btn = landmarks.get("run_btn")
	if run_btn:
		points["run_btn_main"] = (run_btn["x"] + 8.0, run_btn["y"] + 8.0)
	output = landmarks.get("output")
	if output:
		points["output_bg"] = (output["x"] + output["w"] - 16.0, output["y"] + 8.0)
	contract = landmarks.get("contract_box")
	if contract:
		points["contract_paper"] = (contract["x"] + contract["w"] - 30.0, contract["y"] + 12.0)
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
		("ejemplo", _one(proto, "example_select"), _one(cand, "example_select")),
		("editor", _one(proto, "input"), _one(cand, "input")),
		("botones", _one(proto, "run_btn") + _one(proto, "reset_btn"),
		 _one(cand, "run_btn") + _one(cand, "reset_btn")),
		("salida", _one(proto, "output"), _one(cand, "output")),
		("contrato", _one(proto, "contract_box"), _one(cand, "contract_box")),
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


def region_compare331(reference: Path, candidate: Path, box: tuple[int, int, int, int],
                      state: str = "console",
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


CONSOLE_EDGE_KEYS = ("title", "example_select", "input", "run_btn", "reset_btn", "output", "contract_title")


def edge_compare331(proto: dict[str, Any], cand: dict[str, Any], width: int, keys: tuple[str, ...]) -> dict[str, Any]:
	tol = edge_tolerance(width)
	deltas: dict[str, Any] = {}
	max_delta = 0.0
	for key in keys:
		d = _rect_delta(proto.get(key), cand.get(key))
		deltas[key] = d
		if d["max"] is not None:
			max_delta = max(max_delta, d["max"])
	return {"tolerance_px": tol, "max_delta": round(max_delta, 2), "pass": bool(max_delta <= tol), "deltas": deltas}


PROTO_CONSOLE_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const main = document.querySelector('#mainContent') || document.body;
  const byText = (root, txt, sel='button') => root ? Array.from(root.querySelectorAll(sel)).find(e => (e.textContent || '').includes(txt)) || null : null;
  const label = Array.from(main.querySelectorAll('label')).find(e => (e.textContent || '').includes('Cargar ejemplo')) || null;
  const contract = Array.from(main.querySelectorAll('.box')).find(b => (b.textContent || '').includes('Contrato real')) || null;
  const editor = Array.from(main.querySelectorAll('.box')).find(b => b.querySelector('#agInput')) || null;
  return {
    title: rect(document.querySelector('#workspace h1') || main.querySelector('h1') || document.querySelector('h1')),
    example_select: rect(label ? label.querySelector('select') : null),
    input: rect(document.querySelector('#agInput')),
    run_btn: rect(byText(main, 'Ejecutar')),
    reset_btn: rect(byText(main, 'Restablecer')),
    output: rect(document.querySelector('#agOutput')),
    contract_title: rect(contract ? contract.querySelector('strong') : null),
    contract_box: rect(contract),
    box: rect(editor),
  };
}
"""

CAND_CONSOLE_LANDMARKS_JS = r"""
() => {
  const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x: b.x, y: b.y, w: b.width, h: b.height}; };
  const byId = (t) => document.querySelector(`[data-testid="${t}"]`);
  return {
    title: rect(document.querySelector('[data-testid="studio-agents"] h1')),
    example_select: rect(byId('studio-console-example')),
    input: rect(byId('studio-console-input')),
    run_btn: rect(byId('studio-console-run')),
    reset_btn: rect(byId('studio-console-reset')),
    output: rect(byId('studio-console-output')),
    contract_title: rect(byId('studio-console-contract-title')),
    contract_box: rect(byId('studio-console-contract')),
    box: rect(byId('studio-console-editor')),
  };
}
"""


def _rail_open(page: Any, label: str) -> None:
    nav = page.locator("#rail button", has_text=label).first
    if not nav.is_visible():
        page.locator("#topbar button", has_text="Menú").first.click(timeout=10000)
        page.wait_for_timeout(500)
    nav.click(timeout=10000)


def _proto_open_console(page: Any) -> None:
    _rail_open(page, "Agentes")
    page.locator("#mainContent button", has_text="Consola JSON").first.click(timeout=10000)
    page.wait_for_selector("#agInput", timeout=10000)
    page.wait_for_timeout(800)


def _reference_path(kit_root: Path, state: str, width: int) -> Path:
    return kit_root / "referencia" / "estados" / f"consola-{width}.png"


def render_prototype(browser: Any, kit_root: Path, workdir: Path) -> dict[str, Any]:
    """Render the kit prototype states locally: landmarks and raster check."""
    html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
    outdir = workdir / "proto-local"
    outdir.mkdir(parents=True, exist_ok=True)
    landmarks: dict[str, Any] = {}
    screenshots: dict[str, Path] = {}
    openers = {
        "console": (_proto_open_console, PROTO_CONSOLE_LANDMARKS_JS),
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
        cmp_result = region_compare331(reference, shot, box, state)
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
    interactive = {"run_btn", "reset_btn", "example_select", "input"}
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
        if row.get("Caso") == "R9-19" and row.get("Estado") == state and int(row.get("Ancho") or 0) == width:
            return kit_root / row["Referencia"]
    return _reference_path(kit_root, state, width)


def capture_cases(browser: Any, server: WsServer, kit_root: Path, proto: dict[str, Any],
                  runs_dir: Path, run_label: str) -> list[dict[str, Any]]:
    """Capture the three Visual.csv R9-19 cases (console x 3 sizes).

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
            page.goto(server.address + "/projects/hod/agents")
            page.wait_for_selector('[data-testid="studio-agents-tab-console"]', timeout=30000)
            page.locator('[data-testid="studio-agents-tab-console"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-console-input"]', timeout=30000)
            page.locator('[data-testid="studio-console-contract"]').get_by_text("nextPreview").wait_for(timeout=30000)
            try:
                page.wait_for_selector('[data-testid="studio-console-codemode"], [data-testid="studio-console-codemode-unavailable"]', timeout=20000)
            except Exception:
                pass
            page.wait_for_timeout(900)
            page.evaluate("document.fonts.ready")
            shot = outdir / f"{state}-{width}.png"
            page.screenshot(path=str(shot), animations="disabled")
            landmarks_js = CAND_CONSOLE_LANDMARKS_JS
            cand_landmarks = page.evaluate(landmarks_js)
            proto_landmarks = proto["landmarks"][f"{state}-{width}"]
            bands = bands_from_landmarks(state, proto_landmarks, height)
            reference = _visual_reference(kit_root, state, width)
            box = region_box(state, width, height)
            pixels = region_compare331(reference, shot, box, state, bands, proto_landmarks, cand_landmarks)
            edge_keys = CONSOLE_EDGE_KEYS
            edges = edge_compare331(proto_landmarks, cand_landmarks, width, edge_keys)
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


def _tree_snapshot331(workspace_copy: Path) -> dict[str, str]:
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


def _changed_keys331(before: dict[str, str], after: dict[str, str]) -> list[str]:
    return sorted(k for k in set(before) | set(after) if before.get(k) != after.get(k))


def _slug331(title: str) -> str:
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
    """Console journeys as Ilargia over the lab copy (HDB-331 / R9-19).

    The on-disk frontmatter is the independent oracle: every write
    is compared there before/after, and the HOD-only tree diff
    proves the PK/ND copies stay byte-identical. The SDK re-read
    builds the SDK bundle with bun into the throwaway workdir and
    drives the real BoardsClient over its CLI transport.
    """
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    hod_prefix = id_map["projects"]["HOD"]["dir"] + "/"
    journeys: dict[str, Any] = {}
    page_errors: list[str] = []
    tree_before = _tree_snapshot331(workspace_copy)

    def hod_snap() -> dict[str, str]:
        return {k: v for k, v in _tree_snapshot331(workspace_copy).items()
                if k.startswith(hod_prefix)}

    context = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
                                  timezone_id="Europe/Madrid", color_scheme="light")
    context.add_init_script(
        "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
        "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
    )

    def new_page() -> Any:
        page = context.new_page()
        page.on("pageerror", lambda exc: page_errors.append(str(exc)))
        return page

    def open_console(page: Any, base: str | None = None) -> None:
        page.goto((base or server.address) + "/projects/hod/agents")
        page.wait_for_selector('[data-testid="studio-agents-tab-console"]', timeout=30000)
        page.locator('[data-testid="studio-agents-tab-console"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-console-input"]', timeout=30000)
        page.wait_for_timeout(600)

    def fill_run(page: Any, payload_text: str) -> dict[str, Any]:
        page.locator('[data-testid="studio-console-input"]').fill(payload_text)
        page.wait_for_timeout(300)
        page.locator('[data-testid="studio-console-run"]').click(timeout=10000)
        page.wait_for_function(
            "() => { const el = document.querySelector('[data-testid=\"studio-console-output\"]'); "
            "return el && el.textContent.includes('\"status\"'); }",
            timeout=25000,
        )
        page.wait_for_timeout(400)
        raw = page.locator('[data-testid="studio-console-output"]').inner_text(timeout=10000)
        try:
            parsed = json.loads(raw)
            return parsed if isinstance(parsed, dict) else {"_raw": raw}
        except Exception:
            return {"_raw": raw}

    def run_confirmed(page: Any, payload: dict[str, Any]) -> tuple[dict[str, Any], dict[str, Any]]:
        first = fill_run(page, json.dumps(payload, ensure_ascii=False))
        page.wait_for_selector('[data-testid="studio-console-confirm"]', timeout=15000)
        page.locator('[data-testid="studio-console-confirm"]').click(timeout=10000)
        page.wait_for_function(
            "() => { const el = document.querySelector('[data-testid=\"studio-console-output\"]'); "
            "return el && el.textContent.includes('\"succeeded\"'); }",
            timeout=25000,
        )
        page.wait_for_timeout(400)
        raw = page.locator('[data-testid="studio-console-output"]').inner_text(timeout=10000)
        try:
            second = json.loads(raw)
        except Exception:
            second = {"_raw": raw}
        return first, (second if isinstance(second, dict) else {"_raw": raw})

    # J1: create from the agent CLI and open the result in the GUI.
    try:
        tasks_dir = hod_dir / "backlog" / "tasks"
        before_names = {p.name for p in tasks_dir.glob("*.md")} if tasks_dir.is_dir() else set()
        code, out = _run_cli(binary, hod_dir, ["task", "create", "Tarea agente HDB-331"])
        after_names = {p.name for p in tasks_dir.glob("*.md")} if tasks_dir.is_dir() else set()
        new_names = sorted(after_names - before_names)
        agent_id = None
        agent_title_disk = None
        if len(new_names) == 1:
            fm = _frontmatter(tasks_dir / new_names[0])
            agent_id = fm.get("id")
            agent_title_disk = fm.get("title")
        page = new_page()
        page.goto(server.address + "/projects/hod/board")
        page.wait_for_timeout(1800)
        try:
            page.wait_for_selector("text=Tarea agente HDB-331", timeout=15000)
            on_board = True
        except Exception:
            on_board = False
        page.close()
        journeys["crear-agente-abrir-gui"] = {
            "result": "PASS" if (code == 0 and agent_id and agent_title_disk == "Tarea agente HDB-331" and on_board) else "FAIL",
            "id": agent_id, "cli_exit": code, "visible_on_board": on_board,
            "detail": out.strip()[-300:],
        }
    except Exception as exc:  # noqa: BLE001
        journeys["crear-agente-abrir-gui"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}

    # J2: console create — pending writes nothing, confirmation applies once.
    created_id: str | None = None
    try:
        page = new_page()
        open_console(page)
        snap0 = hod_snap()
        first = fill_run(page, json.dumps({"op": "task.create", "title": "Tarea consola HDB-331"}, ensure_ascii=False))
        pending_shot = first.get("status") == "pending_confirmation"
        unchanged_while_pending = hod_snap() == snap0
        page.wait_for_selector('[data-testid="studio-console-confirm"]', timeout=15000)
        page.locator('[data-testid="studio-console-confirm"]').click(timeout=10000)
        page.wait_for_function(
            "() => { const el = document.querySelector('[data-testid=\"studio-console-output\"]'); "
            "return el && el.textContent.includes('\"succeeded\"'); }",
            timeout=25000,
        )
        page.wait_for_timeout(400)
        raw2 = page.locator('[data-testid="studio-console-output"]').inner_text(timeout=10000)
        try:
            second = json.loads(raw2)
        except Exception:
            second = {"_raw": raw2}
        created_id = second.get("tarea") if isinstance(second.get("tarea"), str) else None
        record = _find_record(hod_dir, created_id or "", ("tasks",))
        fm = _frontmatter(record) if record else {}
        page.locator('[data-testid="studio-console-open-task"]').click(timeout=10000)
        try:
            page.wait_for_selector("text=Tarea consola HDB-331", timeout=15000)
            opened = True
        except Exception:
            opened = False
        page.close()
        journeys["consola-crear-confirmar-abrir"] = {
            "result": "PASS" if (pending_shot and unchanged_while_pending and created_id and fm.get("title") == "Tarea consola HDB-331" and opened) else "FAIL",
            "pending_output": first, "confirmed_output_status": second.get("status"),
            "id": created_id, "disk_title": fm.get("title"), "disk_status": fm.get("status"),
            "opened_in_gui": opened,
            "unchanged_while_pending": unchanged_while_pending,
        }
    except Exception as exc:  # noqa: BLE001
        journeys["consola-crear-confirmar-abrir"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}

    # J3: edit in the GUI (console), re-read through CLI and SDK.
    try:
        if not created_id:
            raise RuntimeError("no created task id from J2")
        page = new_page()
        open_console(page)
        _first, second = run_confirmed(page, {"op": "task.edit", "id": created_id, "title": "Tarea consola HDB-331 editada"})
        page.close()
        edited_title = "Tarea consola HDB-331 editada"
        record = _find_record(hod_dir, created_id, ("tasks",))
        disk_title = _frontmatter(record).get("title") if record else None
        cli_doc = _cli_json(binary, hod_dir, ["task", "view", created_id, "--json"])
        cli_title = cli_doc.get("title") or (cli_doc.get("task") or {}).get("title")
        work_root_local = workspace_copy.parent
        sdk_dist = work_root_local / "sdk-dist"
        sdk_src = REPO_ROOT / "crates" / "hodei-boards" / "sdk" / "client.ts"
        build = subprocess.run(
            ["bun", "build", str(sdk_src), "--target=node", f"--outdir={sdk_dist}"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False, timeout=120,
        )
        if build.returncode != 0 or not (sdk_dist / "client.js").is_file():
            raise RuntimeError(f"SDK bundle build failed: {(build.stdout + build.stderr)[-300:]}")
        sdk_script = work_root_local / "sdk_read.mjs"
        sdk_script.write_text(
            "import { BoardsClient, CliTransport } from \"./sdk-dist/client.js\";\n"
            "const client = new BoardsClient(new CliTransport(process.argv[2]), process.argv[3]);\n"
            "const r = client.executeDeclarative({ op: \"task.view\", payload: { id: process.argv[4] }, profile: \"read\" });\n"
            "console.log(JSON.stringify({ status: r.status, code: r.code, id: r.data?.task?.id ?? r.data?.id ?? null, title: r.data?.task?.title ?? r.data?.title ?? null, dataKeys: r.data ? Object.keys(r.data) : [] }));\n",
            encoding="utf-8",
        )
        sdk_proc = subprocess.run(
            ["node", str(sdk_script), str(binary), str(hod_dir), created_id],
            cwd=str(hod_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False, timeout=120,
        )
        sdk_lines = [ln for ln in sdk_proc.stdout.splitlines() if ln.strip().startswith("{")]
        sdk_doc = json.loads(sdk_lines[-1]) if sdk_lines else {}
        journeys["editar-gui-releer-sdk-cli"] = {
            "result": "PASS" if (second.get("status") == "succeeded" and disk_title == edited_title
                                  and cli_title == edited_title and sdk_doc.get("title") == edited_title
                                  and sdk_doc.get("id") == created_id) else "FAIL",
            "id": created_id, "disk_title": disk_title, "cli_title": cli_title,
            "sdk": sdk_doc, "sdk_exit": sdk_proc.returncode,
            "sdk_stderr_tail": sdk_proc.stderr.strip()[-300:],
        }
    except Exception as exc:  # noqa: BLE001
        journeys["editar-gui-releer-sdk-cli"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}

    # J4: reads and previews execute without confirmation and write nothing.
    try:
        page = new_page()
        open_console(page)
        snap0 = hod_snap()
        out_view = fill_run(page, json.dumps({"op": "task.view", "id": "HOD-101"}))
        confirm_after_view = page.locator('[data-testid="studio-console-confirm"]').count()
        out_next = fill_run(page, json.dumps({"op": "task.next"}))
        confirm_after_next = page.locator('[data-testid="studio-console-confirm"]').count()
        unchanged = hod_snap() == snap0
        view_result = out_view.get("resultado") if isinstance(out_view.get("resultado"), dict) else {}
        next_result = out_next.get("resultado") if isinstance(out_next.get("resultado"), dict) else {}
        journeys["consola-lecturas-sin-confirmacion"] = {
            "result": "PASS" if (out_view.get("status") == "succeeded" and view_result.get("id") == "HOD-101"
                                  and out_next.get("status") == "succeeded"
                                  and (next_result.get("selected") or next_result.get("rankedEligible"))
                                  and confirm_after_view == 0 and confirm_after_next == 0 and unchanged) else "FAIL",
            "view_id": view_result.get("id"), "view_title": view_result.get("title"),
            "next_selected": (next_result.get("selected") or {}).get("taskId") if isinstance(next_result.get("selected"), dict) else None,
            "confirm_buttons_after_reads": [confirm_after_view, confirm_after_next],
            "unchanged": unchanged,
        }
        page.close()
    except Exception as exc:  # noqa: BLE001
        journeys["consola-lecturas-sin-confirmacion"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}

    # J5-J7: invalid JSON, invalid input and the read profile write nothing.
    try:
        page = new_page()
        open_console(page)
        snap0 = hod_snap()
        out_json = fill_run(page, "{oops")
        out_missing = fill_run(page, json.dumps({"op": "task.create"}))
        out_unknown = fill_run(page, json.dumps({"op": "task.nope"}))
        out_extra = fill_run(page, json.dumps({"op": "task.view", "id": "HOD-101", "bogus": 1}))
        unchanged_neg = hod_snap() == snap0
        journeys["consola-invalidos-sin-escritura"] = {
            "result": "PASS" if (out_json.get("code") == "INVALID_JSON" and out_json.get("mutated") is False
                                  and out_missing.get("code") == "INVALID_INPUT"
                                  and "title" in (out_missing.get("missingFields") or [])
                                  and out_unknown.get("code") == "UNKNOWN_CAPABILITY"
                                  and out_extra.get("code") == "UNADMITTED_PARAMETER"
                                  and unchanged_neg) else "FAIL",
            "invalid_json": out_json, "missing": out_missing, "unknown": out_unknown, "extra": out_extra,
            "unchanged": unchanged_neg,
        }
        page.close()
    except Exception as exc:  # noqa: BLE001
        journeys["consola-invalidos-sin-escritura"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}

    try:
        page = new_page()
        page.goto(server.address + "/projects/hod/agents")
        page.wait_for_selector('[data-testid="studio-agents-tab-catalog"]', timeout=30000)
        page.locator('[data-testid="studio-agents-tab-catalog"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-agents-catalog-profile"]', timeout=30000)
        page.locator('[data-testid="studio-agents-catalog-profile"]').select_option("read", timeout=10000)
        page.wait_for_timeout(600)
        page.locator('[data-testid="studio-agents-tab-console"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-console-input"]', timeout=30000)
        snap0 = hod_snap()
        out_read = fill_run(page, json.dumps({"op": "task.create", "title": "No debe crearse HDB-331"}, ensure_ascii=False))
        confirm_count = page.locator('[data-testid="studio-console-confirm"]').count()
        unchanged_read = hod_snap() == snap0
        journeys["consola-perfil-lectura-sin-escritura"] = {
            "result": "PASS" if (out_read.get("code") == "READ_ONLY_PROFILE" and out_read.get("mutated") is False
                                  and confirm_count == 0 and unchanged_read) else "FAIL",
            "output": out_read, "confirm_buttons": confirm_count, "unchanged": unchanged_read,
        }
        page.close()
    except Exception as exc:  # noqa: BLE001
        journeys["consola-perfil-lectura-sin-escritura"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}

    # J8: Code Mode matches the real executor probe (HTTP + worker ping).
    try:
        http_status, env_doc = _api_call(server, "GET", "/projects/hod/api/code-mode/environment")
        worker_doc: dict[str, Any] = {}
        worker_err = ""
        proc = subprocess.Popen(
            [str(binary), "code-mode-worker"], cwd=str(hod_dir),
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        try:
            wout, werr = proc.communicate('{"op":"ping","runId":"hdb331"}\n', timeout=60)
            worker_err = (werr or "").strip()[-300:]
            for line in (wout or "").splitlines():
                line = line.strip()
                if line.startswith("{"):
                    try:
                        worker_doc = json.loads(line)
                    except Exception:
                        worker_doc = {}
                    break
        except subprocess.TimeoutExpired:
            proc.kill()
            worker_err = "worker ping timeout"
        page = new_page()
        open_console(page)
        page.wait_for_selector('[data-testid="studio-console-codemode"]', timeout=20000)
        codemode_text = page.locator('[data-testid="studio-console-codemode"]').inner_text(timeout=10000)
        recipe_controls = page.locator('[data-testid="studio-console-codemode-run"]').count()
        page.close()
        journeys["codemode-solo-con-ejecutor"] = {
            "result": "PASS" if (http_status == 200 and env_doc.get("ready") is True
                                  and env_doc.get("executor") == "podman"
                                  and worker_doc.get("op") == "pong" and worker_doc.get("ready") is True
                                  and "sha256:d348" in codemode_text and recipe_controls == 0) else "FAIL",
            "http": {"status": http_status, "ready": env_doc.get("ready"), "reasons": env_doc.get("reasons"),
                     "podmanVersion": env_doc.get("podmanVersion"), "imageVerified": env_doc.get("imageVerified")},
            "worker": {"op": worker_doc.get("op"), "ready": worker_doc.get("ready"),
                       "environment_ready": (worker_doc.get("environment") or {}).get("ready"),
                       "stderr_tail": worker_err},
            "gui_block_has_digest": "sha256:d348" in codemode_text,
            "recipe_controls_in_console": recipe_controls,
        }
    except Exception as exc:  # noqa: BLE001
        journeys["codemode-solo-con-ejecutor"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}

    # J9: runtime absent — Code Mode declared unexposed, no local substitute.
    noproc = None
    try:
        port = free_port()
        base = f"http://127.0.0.1:{port}"
        log_path = workspace_copy.parent / "hdb331-nopodman-server.log"
        env_np = {**os.environ, "PATH": "/nonexistent-hdb331-bin"}
        noproc = subprocess.Popen(
            [str(binary), "browser", "--port", str(port), "--host", "127.0.0.1"],
            cwd=str(workspace_copy), env=env_np,
            stdout=log_path.open("wb"), stderr=subprocess.STDOUT,
        )
        deadline = time.time() + 45
        ready_np = False
        while time.time() < deadline:
            try:
                with urllib.request.urlopen(base + "/api/workspace", timeout=1) as resp:
                    ready_np = resp.status == 200
                    break
            except Exception:
                time.sleep(0.2)
        if not ready_np:
            raise RuntimeError("PATH-stripped server did not become ready")
        with urllib.request.urlopen(base + "/projects/hod/api/code-mode/environment", timeout=20) as resp:
            env_np_doc = json.loads(resp.read().decode("utf-8"))
        context2 = browser.new_context(viewport={"width": 1440, "height": 900}, locale="en-US",
                                       timezone_id="Europe/Madrid", color_scheme="light")
        context2.add_init_script(
            "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
            "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}"
        )
        page2 = context2.new_page()
        page2.on("pageerror", lambda exc: page_errors.append(str(exc)))
        open_console(page2, base=base)
        page2.wait_for_selector('[data-testid="studio-console-codemode-unavailable"]', timeout=20000)
        unavail_text = page2.locator('[data-testid="studio-console-codemode-unavailable"]').inner_text(timeout=10000)
        exposed_block = page2.locator('[data-testid="studio-console-codemode"]').count()
        snap0 = hod_snap()
        out_bad = fill_run(page2, "{oops")
        out_view2 = fill_run(page2, json.dumps({"op": "task.view", "id": "HOD-101"}))
        unchanged_np = hod_snap() == snap0
        page2.close()
        context2.close()
        journeys["codemode-runtime-ausente-sin-sustituto"] = {
            "result": "PASS" if (env_np_doc.get("ready") is False
                                  and "podman_missing" in (env_np_doc.get("reasons") or [])
                                  and exposed_block == 0 and "no expuesto" in unavail_text
                                  and out_bad.get("code") == "INVALID_JSON"
                                  and out_view2.get("status") == "succeeded" and unchanged_np) else "FAIL",
            "environment": {"ready": env_np_doc.get("ready"), "reasons": env_np_doc.get("reasons")},
            "gui_declares_unexposed": "no expuesto" in unavail_text,
            "exposed_blocks": exposed_block,
            "invalid_json_code": out_bad.get("code"), "read_status": out_view2.get("status"),
            "unchanged": unchanged_np,
        }
    except Exception as exc:  # noqa: BLE001
        journeys["codemode-runtime-ausente-sin-sustituto"] = {"result": "FAIL", "detail": f"{type(exc).__name__}: {exc}"}
    finally:
        if noproc is not None:
            noproc.terminate()
            try:
                noproc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                noproc.kill()
                noproc.wait(timeout=10)

    context.close()
    tree_after = _tree_snapshot331(workspace_copy)
    changed = _changed_keys331(tree_before, tree_after)
    unexpected = [k for k in changed if not k.startswith(hod_prefix)]
    journeys["_tree_diff"] = {"ok": not unexpected, "changed": changed, "unexpected": unexpected}
    journeys["_page_errors"] = page_errors[:20]
    return journeys, server



def api_negatives(server: WsServer, binary: Path, workspace_copy: Path,
                  id_map: dict[str, Any]) -> dict[str, Any]:
    """API-level negatives around the console transports (HDB-331)."""
    hod_dir = workspace_copy / id_map["projects"]["HOD"]["dir"]
    checks: dict[str, bool] = {}
    details: dict[str, Any] = {}
    status, doc = _api_call(server, "GET", "/projects/hod/api/capabilities/describe?id=task.nope")
    checks["describe_unknown_absent_404"] = status == 404 and doc.get("status") == "absent"
    details["describe_unknown"] = {"http": status, "status": doc.get("status"), "reason": doc.get("reason")}
    before = _tree_snapshot331(hod_dir)
    status2, _doc2 = _api_call(server, "POST", "/projects/hod/api/tasks", {})
    checks["create_without_title_rejected"] = status2 >= 400
    details["create_without_title_http"] = status2
    checks["create_without_title_no_write"] = _tree_snapshot331(hod_dir) == before
    status3, doc3 = _api_call(server, "GET", "/projects/hod/api/code-mode/environment")
    checks["codemode_environment_shape"] = status3 == 200 and isinstance(doc3.get("ready"), bool)
    details["codemode_environment"] = {"http": status3, "ready": doc3.get("ready"),
                                       "executor": doc3.get("executor"), "reasons": doc3.get("reasons")}
    status4, doc4 = _api_call(
        server, "GET", "/projects/hod/api/capabilities/describe?id=task.create&permission=read")
    checks["describe_write_denied_under_read"] = status4 == 403 and doc4.get("status") == "denied"
    details["describe_write_under_read"] = {"http": status4, "status": doc4.get("status"), "reason": doc4.get("reason")}
    return {"checks": checks, "detail": details}


def _fmt_num(value: Any) -> str:
    number = float(value)
    return str(int(number)) if number == int(number) else f"{number:g}"


def _fmt_es(value: float) -> str:
    text = f"{float(value):g}".replace(".", ",")
    return text if "," in text else text + ",0"


def build_exceptions(run1_cases: list[dict[str, Any]], proto_landmarks: dict[str, Any],
                       same_rasterizer: dict[str, Any] | None, kit_root: Path) -> dict[str, Any]:
    """Measured exceptions for the console region (run1 slices)."""
    def case(width: int) -> dict[str, Any]:
        for entry in run1_cases:
            if entry.get("state") == "console" and entry.get("width") == width:
                return entry
        return {}

    def group(width: int, name: str) -> dict[str, Any]:
        slices = (case(width).get("element_slices") or {}).get("groups") or {}
        return slices.get(name) or {}

    def masked(width: int, name: str) -> int:
        return int(group(width, name).get("pixels_over") or 0)

    def remainder(width: int) -> int:
        return int((case(width).get("element_slices") or {}).get("remainder_pixels_over") or 0)

    floor_values = [float(v["pct_over_threshold"]) for v in (same_rasterizer or {}).values()
                    if v.get("pct_over_threshold") is not None]
    floor_text = (f"{_fmt_es(min(floor_values))}-{_fmt_es(max(floor_values))} %"
                  if floor_values else "sin suelo medido")
    edge_desktop = max(float(case(w).get("edge_max_delta") or 0) for w in (1440, 1280))
    edge_mobile = float(case(390).get("edge_max_delta") or 0)
    flat_max = max(float(c.get("flat_max_delta") or 0) for c in run1_cases) if run1_cases else 0.0

    def bottom_delta(width: int) -> float:
        cand = (case(width).get("candidate_landmarks") or {}).get("contract_box") or {}
        proto = (proto_landmarks.get(f"console-{width}") or {}).get("contract_box") or {}
        if not cand or not proto:
            return 0.0
        return (float(cand["y"]) + float(cand["h"])) - (float(proto["y"]) + float(proto["h"]))

    def fmt_delta(value: float) -> str:
        return f"{value:.2f}".replace(".", ",")

    return {
        "region": (
            "consola en recorte de contenido x=[234,W) escritorio / x=[0,W) movil, y=[0,H), "
            "para las tres filas R9-19 (Visual.csv y Recorridos.csv); el rail (R9-02) queda fuera "
            f"y el topbar compartido entra en el recorte, con su residuo en el resto medido "
            f"({remainder(1440)} px a 1440, {remainder(1280)} px a 1280, {remainder(390)} px a 390). "
            f"Bordes en tolerancia (max {_fmt_es(edge_desktop)} px escritorio / {_fmt_es(edge_mobile)} px movil, tolerancia 4/6) "
            f"y planos a {_fmt_num(flat_max)} (el suelo del rasterizador del kit sin candidato es {floor_text}). "
            "Ninguna excepcion convierte un FAIL numerico en PASS: el veredicto de producto se lee de los casos, "
            "con el exceso descompuesto en bandas y en elementos."
        ),
        "contract_card": (
            f"slice contrato enmascarado de {masked(1440, 'contrato')} px a 1440 "
            f"({masked(1280, 'contrato')} px a 1280, {masked(390, 'contrato')} px a 390): "
            "la tarjeta muestra once filas servidas (salida literal recortada a una linea; el texto completo esta en la pestana Catalogo) y omite las cuatro filas finales del prototipo (Requisitos, Prueba negativa, Recuperacion y Verificacion), que no tienen fuente servida: los glifos de esas filas del prototipo viven en el slice medido y no se sustituyen por textos inventados. Frente a ello, "
            "frente a los resumenes cortos del prototipo; las filas SDK y API salen de los adaptadores reales "
            "de la consola (metodos del SDK y rutas locales), y los booleanos se formatean True/False como en "
            f"la referencia. Las filas servidas son mas largas que los resumenes del prototipo, pero la tarjeta neta es mas corta (borde inferior medido por landmarks: {fmt_delta(bottom_delta(1440))} px a escritorio y {fmt_delta(bottom_delta(390))} px en movil), porque faltan las cuatro filas finales sin fuente servida: filas servidas mas largas, tarjeta neta mas corta. "
            "Su borde inferior queda fuera de CONSOLE_EDGE_KEYS por esta causa declarada aqui, no por ajuste al alza "
            "del veredicto. Rust conserva la autoridad del texto servido."
        ),
        "editor_texts": (
            f"slice ejemplo {masked(1440, 'ejemplo')} px, editor {masked(1440, 'editor')} px, botones "
            f"{masked(1440, 'botones')} px y salida {masked(1440, 'salida')} px a 1440: la ayuda y el marcador "
            "de salida dicen la verdad del transporte real (API local, confirmacion) en lugar del «sin conexion» "
            "y la «simulacion» del prototipo, con longitud y saltos equivalentes medidos."
        ),
        "codemode_block": (
            "El bloque Code Mode bajo las tarjetas (solo presente con el ejecutor disponible) y la linea de "
            "declaracion sin ejecutor viven fuera de los rects elementales: su coste se mide en el resto de "
            "las bandas y en los recorridos codemode-solo-con-ejecutor y codemode-runtime-ausente-sin-sustituto. "
            "Sin controles de ejecucion de recetas en la consola en ningun caso."
        ),
    }


NOT_RUN = [
    "Lector de pantalla real y pintura en pixeles del anillo de foco (roles, estados ARIA, foco y teclado ejercitados por DOM en los recorridos).",
    "Navegador real de la persona fuera del Chromium headless del arnes (no se afirma Safari, Firefox ni el navegador instalado).",
    "Ejecucion de recetas Code Mode desde la consola: el servidor local no compone el servicio hospedado ni el trabajador de equipo; la disponibilidad del ejecutor se prueba con la sonda real GET /api/code-mode/environment y el ping del trabajador code-mode-worker, sin ejecutar ninguna receta y sin sustituirla por ejecucion local (declarado, nunca PASS fingido).",
    "Recorridos en perfil hospedado (la consola es superficie del perfil local; con HODEI_BOARDS_HOSTED_MODE=1 el binario local ni arranca y no hay cobertura hospedada ejecutable sobre el).",
    "Correccion independiente (primera evidencia de R9-19).",
]

RISKS = [
    "La validacion admite los campos declarados por el contrato servido (properties y condicionales) y, solo para task.next, el campo claim que la semantica del SDK ya admite (preview por defecto, reserva solo con claim y confirmacion).",
    "task.next en la consola es preview por defecto (GET /api/work/next): reservar exige claim:true y la confirmacion de escritura, una sola aplicacion.",
    "Las operaciones sin adaptador de consola (escrituras de documentos y decisiones, preguntas, evidencias de escritura, sync y similares) se rechazan con UNSUPPORTED_OPERATION: el select las ejemplifica y describe, pero ejecutarlas aqui seria inventar una ruta; siguen disponibles por CLI y SDK.",
    "El actor de las acciones es el actor local autodeclarado del perfil local, el mismo de la ficha y de las demas paginas Studio; la seleccion del perfil de solo lectura vive en la pestana Catalogo y la consola la aplica antes de emitir peticion alguna (el rechazo lo declara con la alternativa).",
    "La tarjeta de contrato servido es mas corta que la del prototipo pese a que las filas servidas son mas largas que los resumenes (once filas, sin las cuatro finales sin fuente servida): a 720 y en movil el resto de la tarjeta continua bajo el pliegue y se consulta con desplazamiento de pagina; ningun control queda recortado en el DOM (inventario medido por caso).",
]


def default_binary() -> Path | None:
    return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
    proc = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "status", "--porcelain"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
    )
    raw = proc.stdout if proc.returncode == 0 else ""
    lines = [line for line in raw.splitlines() if "compat/evidence/hdb-331" not in line]
    return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary or default_binary()
    kit_root: Path = args.kit
    if not binary or not Path(binary).is_file():
        print("HDB331 BLOCKED: release binary not found (build it or pass --binary)")
        return 2
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB331 BLOCKED: kit not found at {kit_root} (unzip Hodei-Boards-Studio-R9.zip or pass --kit)")
        return 2
    try:
        from playwright.sync_api import sync_playwright  # noqa: F401
    except Exception as exc:  # noqa: BLE001
        print(f"HDB331 BLOCKED: playwright unavailable: {exc}")
        return 2

    integrity_failures: list[str] = []
    out_dir: Path = args.out
    out_dir.mkdir(parents=True, exist_ok=True)
    work_root = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="hdb331-"))
    receipt: dict[str, Any] = {
        "tarea": "HDB-331",
        "alcance": "R9-19 consola JSON: pestana Consola JSON de Agentes Studio servida por Rust sobre la API local existente y los contratos declarativos del SDK (HDB-241/HDB-228), sin sandbox nuevo ni ejecucion de codigo en el cliente; ejemplos generados desde los contratos servidos, validacion previa, previsualizacion de solo lectura, confirmacion explicita y unica para las escrituras y salida estructurada enlazada a la tarea; el perfil de lectura, el JSON invalido y el runtime ausente no escriben ni se sustituyen por ejecucion local, y Code Mode solo se expone con el ejecutor disponible (sonda GET /api/code-mode/environment)",
        "metodo": {
            "regions": "console content crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded)",
            "bands": "console: cabecera/editor_contrato/resto cut at the editor and contract box bottoms, at DOM landmarks measured on the locally rendered prototype",
            "pixels": f"share of region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
            "edges": "DOM rect deltas candidate vs locally rendered prototype (same Chromium), tolerance 4px desktop / 6px mobile; scope is CONSOLE_EDGE_KEYS only (contract card bottom excluded: served rows are longer than the prototype summaries but the net card is shorter because the prototype's final four rows have no served source; measured bottom-edge delta in exceptions)",
            "flats": "median RGB patches within +/-5 per channel at landmark-derived points",
            "journeys": "real mouse travel in Playwright over the workspace lab copy as Ilargia: create a task from the agent CLI and open it on the board; create through the console (pending confirmation writes nothing, confirming applies once) and open the created task from the linked output; edit through the console and re-read the title from disk frontmatter, the CLI (task view --json) and the SDK BoardsClient over its CLI transport; read task.view and preview task.next without confirmation and without writes; prove invalid JSON, missing fields, unknown operation, unadmitted parameter and the read-only catalog profile all reject without writing; prove Code Mode matches the real executor probe (HTTP environment plus code-mode-worker ping, digest pinned) with no recipe controls in the console; restart the server with an empty PATH and prove the runtime-absent console declares Code Mode unexposed, rejects invalid JSON and still serves declarative reads with no writes; API negatives for describe/create/environment; the tree diff proves every write stays inside the HOD lab copy",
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
            "r9_19_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-19"),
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
            for case in run1_cases:
                src = Path(case["candidate"])
                if src.is_file():
                    shutil.copy2(src, out_dir / f"{src.stem}-run1{src.suffix}")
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
            and all(c.get("verdict") == "REQUIERE_REVISION" for c in run1_cases)
            and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2_cases)
            and not cli_run1.get("mismatches") and not cli_run2.get("mismatches")
            and not journey_failures
            and tree_diff.get("ok", False)
        )
        receipt["verdict"] = "PASS" if product_pass else "FAIL"
        receipt["verdict_detail"] = (
            "console region within R9-19 tolerances and journeys pass"
            if product_pass else
            "console region diverges from Studio or a journey failed; see visual cases, journeys, negatives_api, tree_diff and exceptions (excess decomposed in bands and element_slices)")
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
        print(f"HDB331 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
    print(f"HDB331 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
    print(f"HDB331 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
    print(f"HDB331 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
    if integrity_failures:
        return 1
    if args.strict_product and receipt.get("verdict") != "PASS":
        return 1
    return 0


def self_test() -> int:
    """Offline negatives: forged receipt, substituted reference, region drift, slices, frontmatter."""
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB331-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
        if not ok:
            failures.append(name)

    genuine = {"tarea": "HDB-331", "verdict": "FAIL", "kit": {"sha256sums_sha256": "b" * 64}}
    genuine["receipt_sha256"] = receipt_digest(genuine)
    ok_genuine, _ = verify_receipt_object(genuine)
    expect("genuine-receipt-verifies", ok_genuine)
    ok_forged, detail = verify_receipt_object(forge_receipt(dict(genuine)))
    expect("forged-receipt-detected", not ok_forged, detail)
    with tempfile.TemporaryDirectory(prefix="hdb331-selftest-") as tmp:
        root = Path(tmp)
        rel = "referencia/estados/consola-1440.png"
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

        with tempfile.TemporaryDirectory(prefix="hdb331-region-") as tmp:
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
            ok_same = region_compare331(ref_p, same_p, (0, 0, 400, 200), "console")
            ok_shift = region_compare331(ref_p, shifted_p, (0, 0, 400, 200), "console")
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
            ok_sliced = region_compare331(ref_p, sliced_p, (0, 0, 400, 200), "console", None, land, land)
            slices = ok_sliced.get("element_slices") or {}
            groups = slices.get("groups") or {}
            expect("element-slices-title", groups.get("titulo", {}).get("pixels_over") == 800, str(groups.get("titulo", {}).get("pixels_over")))
            expect("element-slices-title-raw", groups.get("titulo", {}).get("pixels_over_raw") == 800, str(groups.get("titulo", {}).get("pixels_over_raw")))
            expect("element-slices-reconcile", slices.get("sum_pixels_over") == 800 and slices.get("remainder_pixels_over") == 0,
                   f"sum={slices.get('sum_pixels_over')} rem={slices.get('remainder_pixels_over')}")
    except ImportError as exc:
        print(f"HDB331-SELFTEST region-comparator: BLOCKED {exc}")
        failures.append("region-comparator-blocked")
    if failures:
        print(f"HDB331-SELFTEST result: FAIL failures={','.join(failures)}")
        return 1
    print("HDB331-SELFTEST result: PASS")
    return 0


def verify_mode(receipt_path: Path) -> int:
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        print(f"HDB331-VERIFY FAIL: cannot read receipt: {exc}")
        return 1
    ok, detail = verify_receipt_object(receipt)
    print(f"HDB331-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
    if not ok:
        return 1
    manifest_path = receipt_path.parent / "reference-manifest.json"
    if manifest_path.is_file():
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        expected = receipt.get("kit", {}).get("unique_references")
        actual_count = manifest.get("unique_references")
        digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
        print(f"HDB331-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
        if actual_count != expected or not digest_ok:
            return 1
    print(f"HDB331-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="R9-19 JSON console harness and receipt (HDB-331).")
    parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
    parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB331_KIT", "/tmp/muse-r9-85Tbsb")), help="Extracted Studio R9 kit root")
    parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-331")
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






