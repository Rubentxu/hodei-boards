#!/usr/bin/env python3
"""Double-veil correction evidence harness (HDB-342, patch 0162).

HDB-341 measured six Studio task-sheet states at desktop sizes with a
double veil over the visible board strip: the correct
``.studio-task-backdrop-fill`` ``rgba(17,27,55,.34)`` (patch 0031) plus
the ``TaskPageLayer`` wrapper's ``bg-black/25 dark:bg-black/60`` layer
(patch 0038), which was not suppressed when the wrapper went ``fixed``
for the Studio frame (``coverFrame``). The strip differed from the kit
reference in ~95.4% (1440) / ~96.5% (1280) of its pixels while each
sheet itself already measured <=1% -- except ``relaciones-1440``
(1.048% sheet, served-data residual, class C in HDB-341), which this
harness declares and does not repaint.

Patch 0162 suppresses ``bg-black/25 dark:bg-black/60`` ONLY when
``coverFrame`` (``studioFrame && presentation === 'panel'``). This
harness re-measures, on ONE build-once artifact:

- the 12 desktop cases (conversacion, ejecucion, expediente,
  responder, detalle, relaciones at 1440 and 1280) fresh against the
  kit: delivered-region pixels, sheet crop, strip/sheet bands, a
  DOM composition probe at (300,300) (TaskPageLayer wrapper class and
  computed background, backdrop fill, layer stack) and a strip-pixel
  probe (pixel at (260,300) candidate vs reference, strip mean delta);
- the same 6 states at 390 against the HDB-341 persisted captures
  (pixel delta in the same region; no material change expected);
- the classic panel presentation (Studio navigation off): the wrapper
  computed style must keep ``bg-black/25`` as its only veil;
- the HDB-339 keyboard sequences verbatim (Tab x30 wrap + Escape to
  opener, Shift+Tab cycle, nested archive-dialog cycle), reusing
  ``hdb339_receipt.keyboard_journeys``.

References are the kit oracle, verified by SHA and never regenerated
from the candidate. HDB-341 evidence is read-only historical input;
its persisted detalle captures are copied here as the declared
``antes-*`` row of the before/after pair.

Exit-code contract (no false successes):

- ``0`` -- harness integrity holds (kit verifies, seed/CLI agrees,
  every planned capture executed and recorded).
- ``1`` -- harness integrity failure (including malformed/repainted
  evidence in ``--verify``).
- ``2`` -- BLOCKED: binary, kit, browser or memory unavailable.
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
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

from hdb308_receipt import (  # noqa: E402
    FIXED_TIME_UTC,
    binary_fingerprint,
    bundle_fingerprint,
    compare_cli_to_seed,
    default_binary as _default_binary_308,
    forge_receipt,
    load_visual,
    receipt_digest,
    sha256_file,
    verify_receipt_object,
    verify_references,
)
from hdb308_seed import build_seed  # noqa: E402
from hdb309_receipt import WsServer  # noqa: E401,F401
from hdb322_receipt import _seed_library_folders  # noqa: E402
from hdb326_receipt import _seed_adr_body  # noqa: E402
from hdb333_receipt import _align_dependencies, _align_placeholders  # noqa: E402
from hdb334_receipt import (  # noqa: E402
    _seed_review_preview334,
    edge_tolerance,
    pixel_compare334,
    region_box,
)
from hdb335_receipt import (  # noqa: E402
    _prepare_state335,
    inherited_edge_flat335,
)
from hdb339_receipt import keyboard_journeys, pixel_delta_between  # noqa: E402

PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
PIXEL_PCT_TOLERANCE_PP = 0.001
MALFORMED_LABEL = "MALFORMED-REPAINTED EVIDENCE"
VIEWPORTS = [(1440, 900), (1280, 720), (390, 844)]
SHEET_STATES = ["conversacion", "ejecucion", "expediente", "responder",
                "detalle", "relaciones"]
SHEET_W = 980
RAIL_W = 234
RESIDUAL_CASE = "relaciones-1440"
PRIOR341_RECEIPT = REPO_ROOT / "compat" / "evidence" / "hdb-341" / "receipt.json"
PRIOR341_DIR = REPO_ROOT / "compat" / "evidence" / "hdb-341"
EXPECTED_KEYS = [f"{s}-{w}" for s in SHEET_STATES for w in (1440, 1280, 390)]
DESKTOP_KEYS = [f"{s}-{w}" for s in SHEET_STATES for w in (1440, 1280)]
MOBILE_KEYS = [f"{s}-390" for s in SHEET_STATES]

NOT_RUN = [
    {
        "item": "Lector de pantalla real (recorrido hablado de la ficha)",
        "cause": "Sin canal de captura de voz en el arnes headless (Orca presente, no conducido sobre Chromium headless; misma causa que HDB-334/HDB-339/HDB-340).",
        "substitute": "Arbol de accesibilidad de Chromium por CDP sobre la ficha abierta (ax_tree_open_sheet de la secuencia tab_cycle de HDB-339) e inventario DOM de roles/nombres registrado en journeys.",
    },
    {
        "item": "Pintura en pixeles del anillo de foco",
        "cause": "El foco visible se midio a nivel de estilo computado (outlineStyle/outlineWidth/boxShadow de document.activeElement en cada parada de HDB-339); los pixeles del anillo no se segmentan por control.",
        "substitute": "getComputedStyle del elemento enfocado por parada, registrado en journeys.",
    },
    {
        "item": "Navegador real fuera de Chromium headless",
        "cause": "Solo Chromium headless via Playwright ejercitado; ningun Safari/Firefox reclamado.",
        "substitute": "Eventos reales de teclado/puntero en Chromium headless.",
    },
    {
        "item": "Revision independiente en frio del parche 0162",
        "cause": "El dictamen goldfish que fijo el alcance (suprimir solo cuando coverFrame) viene de HDB-341; una re-revision independiente del propio 0162 no se ha ejecutado en esta tarea.",
        "substitute": "Secuencias exactas de HDB-339 re-ejecutadas aqui parada a parada y remedida de pixeles contra el kit con re-derivacion en --verify.",
    },
    {
        "item": "cargo test del workspace completo",
        "cause": "Fuera del alcance por disciplina de memoria: solo el focal capability_traversal -j2.",
        "substitute": "Focal capability_traversal persistido a 162 en capability-traversal.txt.",
    },
]


def _mem_available_gib() -> float:
    for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
        if line.startswith("MemAvailable:"):
            return int(line.split()[1]) / 1024 / 1024
    return 0.0


def _prior341_cases() -> dict[str, dict[str, Any]]:
    receipt = json.loads(PRIOR341_RECEIPT.read_text(encoding="utf-8"))
    out: dict[str, dict[str, Any]] = {}
    for case in (receipt.get("visual") or {}).get("cases") or []:
        key = f"{case['state']}-{case['width']}"
        out[key] = {
            "verdict": case.get("verdict"),
            "pct_over_threshold": case.get("pct_over_threshold"),
            "sheet_crop_pct": case.get("sheet_crop_pct"),
            "candidate_sha256": case.get("candidate_sha256"),
            "receipt_sha256": sha256_file(PRIOR341_RECEIPT),
        }
    return out


PROBE_JS = """() => {
  const layers = [];
  const stack = document.elementsFromPoint(Math.min(300, innerWidth - 50), 300);
  for (const el of stack) {
    const cs = getComputedStyle(el);
    const r = el.getBoundingClientRect();
    if (r.width > 0 && (cs.backgroundColor !== 'rgba(0, 0, 0, 0)'
        || el.tagName === 'DIALOG' || (el.className || '').includes('backdrop'))) {
      layers.push({tag: el.tagName, testid: el.getAttribute('data-testid'),
        cls: String(el.className || '').slice(0, 120), bg: cs.backgroundColor,
        opacity: cs.opacity,
        rect: [Math.round(r.x), Math.round(r.y), Math.round(r.width), Math.round(r.height)]});
    }
  }
  const fill = document.querySelector('.studio-task-backdrop-fill');
  const fillInfo = fill ? {bg: getComputedStyle(fill).backgroundColor,
    rect: (() => { const r = fill.getBoundingClientRect();
      return [Math.round(r.x), Math.round(r.y), Math.round(r.width), Math.round(r.height)]; })()}
    : null;
  let taskLayer = null;
  for (let el = fill; el && !taskLayer; el = el.parentElement) {
    if ((el.className || '').includes('isolate')) {
      const cs = getComputedStyle(el);
      const r = el.getBoundingClientRect();
      taskLayer = {cls: String(el.className), bg: cs.backgroundColor,
        position: cs.position,
        rect: [Math.round(r.x), Math.round(r.y), Math.round(r.width), Math.round(r.height)]};
    }
  }
  const panel = document.querySelector('[data-testid="studio-task-panel"]');
  return {layersAt300x300: layers.slice(0, 8), backdropFill: fillInfo,
    taskLayer, panelPresent: Boolean(panel)}; }"""


CLASSIC_PROBE_JS = """() => {
  const found = [];
  for (const el of document.querySelectorAll('div')) {
    if ((el.className || '').includes('isolate')) {
      const cs = getComputedStyle(el);
      const r = el.getBoundingClientRect();
      found.push({cls: String(el.className).slice(0, 160), bg: cs.backgroundColor,
        position: cs.position,
        rect: [Math.round(r.x), Math.round(r.y), Math.round(r.width), Math.round(r.height)]});
    }
  }
  const fill = document.querySelector('.studio-task-backdrop-fill');
  return {isolateLayers: found,
    studioBackdropFillPresent: Boolean(fill),
    studioTaskPanelPresent: Boolean(document.querySelector('[data-testid="studio-task-panel"]')),
    studioFlagOff: localStorage.getItem('hodei.studioNavigation') === 'false'}; }"""


def reference_path(kit_root: Path, state: str, width: int) -> Path:
    for sub in ("pantallas", "estados"):
        cand = kit_root / "referencia" / sub / f"{state}-{width}.png"
        if cand.is_file():
            return cand
    return kit_root / "referencia" / "pantallas" / f"{state}-{width}.png"


def band_decomposition(reference: Path, candidate: Path,
                       box: tuple[int, int, int, int], width: int) -> dict[str, Any]:
    """Strip/sheet (desktop) or thirds (mobile) pixel counts in the region."""
    from PIL import Image
    import numpy as np
    ref = np.asarray(Image.open(reference).convert("RGB")).astype(int)
    cand = np.asarray(Image.open(candidate).convert("RGB")).astype(int)
    x0, y0, x1, y1 = box
    diff = np.abs(ref[y0:y1, x0:x1] - cand[y0:y1, x0:x1]).max(axis=2) > PIXEL_THRESHOLD_RGB
    bands: list[dict[str, Any]] = []

    def add(name: str, sub: Any) -> None:
        bands.append({"band": name, "pixels_over": int(sub.sum()),
                      "region_pixels": int(sub.size),
                      "pct": round(float(sub.mean() * 100.0), 3) if sub.size else 0.0})

    if width > 390:
        sx = max(x0, width - SHEET_W)
        add(f"visible-board-strip x=[{x0},{sx})", diff[:, :sx - x0])
        add(f"sheet x=[{sx},{x1})", diff[:, sx - x0:])
    else:
        w = diff.shape[1]
        for i, (a, b) in enumerate([(0, w // 3), (w // 3, 2 * w // 3), (2 * w // 3, w)]):
            add(f"x-third-{i + 1}", diff[:, a:b])
    return {"bands": bands, "total_over": int(diff.sum())}


def strip_probe(reference: Path, candidate: Path, width: int, height: int) -> dict[str, Any]:
    """Strip composition probe: one veil == strip pixel equal to reference.

    Pixel at (260,300) (inside the visible strip at both desktop sizes)
    plus the whole-strip mean colour delta, all from the PNG bytes.
    """
    from PIL import Image
    import numpy as np
    if width <= 390:
        return {"applies": False, "reason": "390: sheet covers the full width, no visible strip"}
    ref = np.asarray(Image.open(reference).convert("RGB")).astype(int)
    cand = np.asarray(Image.open(candidate).convert("RGB")).astype(int)
    x1 = width - SHEET_W
    strip_ref = ref[0:height, RAIL_W:x1]
    strip_cand = cand[0:height, RAIL_W:x1]
    px_ref = [int(v) for v in ref[300, 260]]
    px_cand = [int(v) for v in cand[300, 260]]
    mean_ref = [round(float(v), 2) for v in strip_ref.reshape(-1, 3).mean(axis=0)]
    mean_cand = [round(float(v), 2) for v in strip_cand.reshape(-1, 3).mean(axis=0)]
    return {
        "applies": True,
        "strip_x": [RAIL_W, int(x1)],
        "pixel_260_300_reference_rgb": px_ref,
        "pixel_260_300_candidate_rgb": px_cand,
        "pixel_260_300_max_delta": int(max(abs(a - b) for a, b in zip(px_ref, px_cand))),
        "strip_mean_reference_rgb": mean_ref,
        "strip_mean_candidate_rgb": mean_cand,
        "strip_mean_max_delta": round(max(abs(a - b) for a, b in zip(mean_ref, mean_cand)), 2),
    }


def capture_sheets(browser: Any, server: WsServer, kit_root: Path,
                   out_dir: Path, allocated: dict[str, Any],
                   prior: dict[str, dict[str, Any]]) -> list[dict[str, Any]]:
    """Fresh captures of the 6 sheet states x3 sizes (HDB-335 navigation)."""
    cases: list[dict[str, Any]] = []
    for width, height in VIEWPORTS:
        ctx = browser.new_context(
            viewport={"width": width, "height": height}, locale="en-US",
            timezone_id="Europe/Madrid", color_scheme="light")
        ctx.add_init_script(
            "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
            "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}")
        try:
            for state in SHEET_STATES:
                page = ctx.new_page()
                reference = reference_path(kit_root, state, width)
                box = region_box(state, width, height)
                inherited = inherited_edge_flat335(state, width)
                tol = edge_tolerance(width)
                key = f"{state}-{width}"
                case: dict[str, Any] = {
                    "state": state, "width": width, "height": height,
                    "reference": str(reference.relative_to(kit_root)) if reference.is_file() else str(reference),
                    "region_box": list(box),
                    "edge_max_delta_inherited": inherited["edge_max_delta"],
                    "edge_tolerance_px": tol,
                    "edge_pass_inherited": bool(inherited["edge_max_delta"] is not None
                                                and float(inherited["edge_max_delta"]) <= tol),
                    "flat_max_delta_inherited": inherited["flat_max_delta"],
                    "flat_pass_inherited": bool(inherited["flat_max_delta"] is not None
                                                and float(inherited["flat_max_delta"]) <= FLAT_TOLERANCE),
                    "inherited_source": inherited["source"],
                    "inherited_found": inherited["found"],
                    "prior341": prior.get(key),
                }
                try:
                    try:
                        page.clock.set_fixed_time(FIXED_TIME_UTC)
                    except Exception:
                        pass
                    _prepare_state335(page, server, state, allocated)
                    try:
                        case["composition_probe"] = page.evaluate(PROBE_JS)
                    except Exception as exc:  # noqa: BLE001
                        case["composition_probe"] = {"error": f"{type(exc).__name__}: {str(exc)[:200]}"}
                    page.evaluate("document.fonts.ready")
                    shot = out_dir / f"{state}-{width}.png"
                    page.screenshot(path=str(shot), animations="disabled")
                    pixels = pixel_compare334(reference, shot, box)
                    sheet_pct = None
                    if width > 390:
                        sheet_pct = pixel_compare334(
                            reference, shot, (width - SHEET_W, 0, width, height)).get("pct_over_threshold")
                    bands = band_decomposition(reference, shot, box, width)
                    case.update({
                        "verdict": pixels.get("verdict"),
                        "pixel_verdict_region": pixels.get("verdict"),
                        "sheet_crop_pct": sheet_pct,
                        "sheet_verdict": ("REQUIERE_REVISION"
                                          if sheet_pct is not None and sheet_pct <= MAX_PCT_OVER
                                          else ("DIFERENCIA" if sheet_pct is not None else None)),
                        "pct_over_threshold": pixels.get("pct_over_threshold"),
                        "pixels_over": pixels.get("pixels_over"),
                        "region_pixels": pixels.get("region_pixels"),
                        "outlier_bbox": pixels.get("outlier_bbox"),
                        "bands": bands,
                        "strip_probe": strip_probe(reference, shot, width, height),
                        "candidate": shot.name,
                        "candidate_sha256": sha256_file(shot),
                    })
                    if width == 390:
                        before = PRIOR341_DIR / f"{state}-390.png"
                        if before.is_file():
                            case["delta_vs_hdb341_390"] = pixel_delta_between(before, shot, box)
                            case["delta_vs_hdb341_390"]["before_file"] = f"compat/evidence/hdb-341/{state}-390.png"
                            case["delta_vs_hdb341_390"]["before_sha256"] = sha256_file(before)
                except Exception as exc:  # noqa: BLE001
                    case.update({"verdict": "NOT_RUN", "pixel_verdict_region": "NOT_RUN",
                                 "capture_error": f"{type(exc).__name__}: {str(exc)[:300]}"})
                cases.append(case)
                page.close()
        finally:
            ctx.close()
    return cases


def classic_probe(browser: Any, server: WsServer, out_dir: Path,
                  allocated: dict[str, Any]) -> dict[str, Any]:
    """Classic panel (Studio navigation off): bg-black/25 must remain."""
    aid = str(allocated["HOD-101"])
    ctx = browser.new_context(viewport={"width": 1440, "height": 900},
                              locale="en-US", timezone_id="Europe/Madrid",
                              color_scheme="light")
    ctx.add_init_script(
        "try { localStorage.setItem('hodei.studioNavigation', 'false'); "
        "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}")
    page = ctx.new_page()
    result: dict[str, Any] = {"url": f"/projects/hod/board?task={aid}"}
    try:
        page.goto(server.address + f"/projects/hod/board?task={aid}")
        page.wait_for_selector('div[class~="isolate"]', timeout=30000)
        page.wait_for_timeout(1100)
        result["probe"] = page.evaluate(CLASSIC_PROBE_JS)
        shot = out_dir / "classic-detalle-1440.png"
        page.screenshot(path=str(shot), animations="disabled")
        result["candidate"] = shot.name
        result["candidate_sha256"] = sha256_file(shot)
        layers = (result.get("probe") or {}).get("isolateLayers") or []
        layer = next((x for x in layers if "bg-black/25" in x.get("cls", "")), None)
        result["task_layer_with_bg_black_25"] = layer
        result["result"] = "PASS" if layer and layer.get("bg") not in (None, "rgba(0, 0, 0, 0)") else "FAIL"
    except Exception as exc:  # noqa: BLE001
        result["result"] = "FAIL"
        result["error"] = f"{type(exc).__name__}: {str(exc)[:300]}"
    finally:
        page.close()
        ctx.close()
    return result


def antes_copies(out_dir: Path) -> list[dict[str, Any]]:
    """Copy the HDB-341 persisted detalle captures as declared before-row.

    Source files stay untouched in hdb-341; copies here are byte-identical
    (sha256 recorded and re-checked in --verify).
    """
    rows = []
    for width in (1440, 1280):
        src = PRIOR341_DIR / f"detalle-{width}.png"
        dst = out_dir / f"antes-detalle-{width}.png"
        if src.is_file():
            shutil.copy2(src, dst)
            rows.append({"case": f"detalle-{width}", "source": f"compat/evidence/hdb-341/detalle-{width}.png",
                         "source_sha256": sha256_file(src), "copy": dst.name,
                         "copy_sha256": sha256_file(dst)})
        else:
            rows.append({"case": f"detalle-{width}", "source": f"compat/evidence/hdb-341/detalle-{width}.png",
                         "source_sha256": None, "copy": dst.name, "copy_sha256": None})
    return rows


def _case_key(case: dict[str, Any]) -> str:
    return f"{case.get('state')}-{case.get('width')}"


def composition_ok(case: dict[str, Any]) -> bool:
    """Single veil in Studio frame: wrapper fixed+transparent, fill present."""
    probe = case.get("composition_probe") or {}
    layer = probe.get("taskLayer") or probe.get("task_layer") or {}
    fill = probe.get("backdropFill") or {}
    cls = layer.get("cls") or ""
    return bool(
        probe.get("panelPresent")
        and "fixed" in cls
        and "bg-black/25" not in cls
        and layer.get("bg") == "rgba(0, 0, 0, 0)"
        and fill.get("bg") == "rgba(17, 27, 55, 0.34)")


def strip_band_pct(case: dict[str, Any]) -> float | None:
    for band in ((case.get("bands") or {}).get("bands") or []):
        if str(band.get("band", "")).startswith("visible-board-strip"):
            return band.get("pct")
    return None


def evaluate_product(cases: list[dict[str, Any]], classic: dict[str, Any],
                     journeys: dict[str, Any]) -> dict[str, Any]:
    by_key = {_case_key(c): c for c in cases}
    def pct_of(key: str, field: str) -> float | None:
        case = by_key.get(key) or {}
        value = case.get(field)
        return float(value) if isinstance(value, (int, float)) else None

    def over(key: str, field: str) -> bool:
        value = pct_of(key, field)
        return value is None or value > MAX_PCT_OVER

    desktop_region_failing = [k for k in DESKTOP_KEYS if over(k, "pct_over_threshold")]
    desktop_sheet_failing = [k for k in DESKTOP_KEYS if k != RESIDUAL_CASE and over(k, "sheet_crop_pct")]
    strip_failing = []
    for k in DESKTOP_KEYS:
        pct = strip_band_pct(by_key.get(k) or {})
        if pct is None or float(pct) > MAX_PCT_OVER:
            strip_failing.append(k)
    composition_failing = [k for k in DESKTOP_KEYS
                           if not composition_ok(by_key.get(k) or {})]
    mobile_failing = []
    mobile_max_delta = 0.0
    mobile_region_deltas: dict[str, float] = {}
    for k in MOBILE_KEYS:
        case = by_key.get(k) or {}
        delta = case.get("delta_vs_hdb341_390") or {}
        pct = delta.get("pct_over_32")
        if pct is None:
            mobile_failing.append(k)
            continue
        mobile_max_delta = max(mobile_max_delta, float(pct))
        # Material change at 390 is judged on the region percentage drift
        # vs HDB-341 (<=0.1 pp), not on raw pixel delta: the between-run
        # raster noise floor measured in HDB-339 is ~1376 px (~0.43% of
        # the 390x844 region) even for byte-equivalent render paths, so
        # pct_over_32 vs the 341 PNGs is recorded but not the criterion.
        fresh = case.get("pct_over_threshold")
        prior_pct = (case.get("prior341") or {}).get("pct_over_threshold")
        if isinstance(fresh, (int, float)) and isinstance(prior_pct, (int, float)):
            drift = round(abs(float(fresh) - float(prior_pct)), 3)
            mobile_region_deltas[k] = drift
            if drift > 0.1:
                mobile_failing.append(k)
        else:
            mobile_failing.append(k)
    keyboard = {
        "tab_cycle": (journeys.get("tab_cycle") or {}).get("result"),
        "shift_tab_cycle": (journeys.get("shift_tab_cycle") or {}).get("result"),
        "nested_dialog_cycle": (journeys.get("nested_dialog_cycle") or {}).get("result"),
    }
    keyboard_ok = all(v == "PASS" for v in keyboard.values())
    residual = by_key.get(RESIDUAL_CASE) or {}
    ok = (not desktop_region_failing and not desktop_sheet_failing
          and not strip_failing and not composition_failing and not mobile_failing
          and classic.get("result") == "PASS" and keyboard_ok)
    return {
        "verdict": "PASS" if ok else "FAIL",
        "desktop_region_failing": desktop_region_failing,
        "desktop_sheet_failing_except_residual": desktop_sheet_failing,
        "residual_case": {
            "case": RESIDUAL_CASE,
            "sheet_crop_pct": residual.get("sheet_crop_pct"),
            "pct_over_threshold": residual.get("pct_over_threshold"),
            "verdict": "DIFERENCIA (residual de dato, clase C de HDB-341, declarado; no repintado)",
            "note": "1,048 % de hoja medido en HDB-341 por filas de subtareas/documentos frente a la demo del prototipo (EXC-318-2/3); este parche no toca datos y no voltea este veredicto.",
        },
        "strip_failing": strip_failing,
        "composition_failing": composition_failing,
        "mobile390_failing": mobile_failing,
        "mobile390_max_delta_pct_over_32_vs_hdb341": round(mobile_max_delta, 4),
        "mobile390_region_pct_delta_vs_hdb341": mobile_region_deltas,
        "mobile390_max_region_pct_delta_vs_hdb341": round(max(mobile_region_deltas.values()), 3) if mobile_region_deltas else None,
        "mobile390_criterion": "abs(region pct - HDB-341 region pct) <= 0.1 pp per case; pct_over_32 vs 341 PNGs recorded as run-to-run raster noise (HDB-339 floor ~0.43% at 390)",
        "classic_result": classic.get("result"),
        "keyboard_results": keyboard,
        "keyboard_ok": keyboard_ok,
    }


def structural_errors(receipt: dict[str, Any]) -> list[str]:
    errors: list[str] = []
    visual = receipt.get("visual") or {}
    cases = visual.get("cases") or []
    if visual.get("expected_cases") != 18 or len(cases) != 18:
        errors.append(f"visual inventory violated: expected 18 cases, got {visual.get('expected_cases')!r}/{len(cases)}")
    keys = sorted(_case_key(c) for c in cases)
    if keys != sorted(EXPECTED_KEYS):
        errors.append(f"visual keys violated: {keys} != expected 18 sheet cases")
    bo = (receipt.get("binario") or {}).get("build_once_receipt")
    if bo in (None, "NOT_FOUND") or not isinstance(bo, dict) or not bo.get("artifact_matches"):
        errors.append("binario.build_once_receipt violated: persisted build-once with matching artifact required")
    product = receipt.get("product") or {}
    def _over_recorded(key: str) -> bool:
        case = next((c for c in cases if _case_key(c) == key), {}) or {}
        value = case.get("pct_over_threshold")
        return not isinstance(value, (int, float)) or float(value) > MAX_PCT_OVER

    recomputed_region = [k for k in DESKTOP_KEYS if _over_recorded(k)]
    if product.get("desktop_region_failing") != recomputed_region:
        errors.append("product.desktop_region_failing violated: recorded != recomputed from case pcts")
    journeys = receipt.get("journeys") or {}
    recorded_kb = product.get("keyboard_results") or {}
    actual_kb = {
        "tab_cycle": (journeys.get("tab_cycle") or {}).get("result"),
        "shift_tab_cycle": (journeys.get("shift_tab_cycle") or {}).get("result"),
        "nested_dialog_cycle": (journeys.get("nested_dialog_cycle") or {}).get("result"),
    }
    if recorded_kb != actual_kb:
        errors.append("product.keyboard_results violated: recorded != journeys results")
    classic = receipt.get("classic_panel") or {}
    layer = classic.get("task_layer_with_bg_black_25") or {}
    classic_recomputed = "PASS" if ("bg-black/25" in (layer.get("cls") or "")
                                    and layer.get("bg") not in (None, "rgba(0, 0, 0, 0)")) else "FAIL"
    if classic.get("result") != classic_recomputed or product.get("classic_result") != classic_recomputed:
        errors.append("classic_panel violated: recorded result != recomputed from persisted probe")
    for row in receipt.get("antes") or []:
        if row.get("source_sha256") != row.get("copy_sha256") or not row.get("source_sha256"):
            errors.append(f"antes copy violated for {row.get('case')}: copy sha != source sha")
    return errors


def pixel_rederivation_errors(receipt: dict[str, Any], ev_dir: Path,
                              kit_root: Path) -> tuple[list[str], int]:
    """Re-derive region (and sheet) pcts from persisted PNGs vs the kit."""
    errors: list[str] = []
    checked = 0
    for case in (receipt.get("visual") or {}).get("cases") or []:
        recorded = case.get("pct_over_threshold")
        if recorded is None:
            continue
        key = _case_key(case)
        cand = ev_dir / str(case.get("candidate") or "")
        ref = reference_path(kit_root, str(case.get("state")), int(case.get("width") or 0))
        box = case.get("region_box")
        if not cand.is_file() or not ref.is_file() or not (isinstance(box, list) and len(box) == 4):
            errors.append(f"pixel re-derivation unavailable {key}: candidate/kit/box missing")
            continue
        res = pixel_compare334(ref, cand, tuple(int(v) for v in box))
        recomputed = res.get("pct_over_threshold")
        if recomputed is None:
            errors.append(f"pixel re-derivation failed {key}")
            continue
        checked += 1
        if abs(float(recomputed) - float(recorded)) > PIXEL_PCT_TOLERANCE_PP + 1e-9:
            errors.append(f"pixel pct mismatch {key}: recorded {recorded} vs re-derived {recomputed}")
        if case.get("pixels_over") is not None and res.get("pixels_over") != case["pixels_over"]:
            errors.append(f"pixels_over mismatch {key}")
        if case.get("region_pixels") is not None and res.get("region_pixels") != case["region_pixels"]:
            errors.append(f"region_pixels mismatch {key}")
        if int(case.get("width") or 0) > 390 and case.get("sheet_crop_pct") is not None:
            w, h = int(case["width"]), int(case["height"])
            sheet = pixel_compare334(ref, cand, (w - SHEET_W, 0, w, h))
            if sheet.get("pct_over_threshold") is None or abs(float(sheet["pct_over_threshold"]) - float(case["sheet_crop_pct"])) > PIXEL_PCT_TOLERANCE_PP + 1e-9:
                errors.append(f"sheet pct mismatch {key}: recorded {case['sheet_crop_pct']} vs re-derived {sheet.get('pct_over_threshold')}")
    return errors, checked


def _repo_status_excluding_evidence() -> str:
    proc = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "status", "--porcelain"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False)
    raw = proc.stdout if proc.returncode == 0 else ""
    lines = [line for line in raw.splitlines() if "compat/evidence/hdb-342" not in line
             and "compat/runner/hdb342" not in line]
    return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary or default_binary()
    kit_root: Path = args.kit
    if not binary or not Path(binary).is_file():
        print("HDB342 BLOCKED: release binary not found (build it or pass --binary)")
        return 2
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB342 BLOCKED: kit not found at {kit_root} (pass --kit)")
        return 2
    if _mem_available_gib() < 20.0:
        print(f"HDB342 BLOCKED: MemAvailable {_mem_available_gib():.1f} GiB < 20 GiB")
        return 2
    try:
        from playwright.sync_api import sync_playwright  # noqa: F401
    except Exception as exc:  # noqa: BLE001
        print(f"HDB342 BLOCKED: playwright unavailable: {exc}")
        return 2
    integrity_failures: list[str] = []
    out_dir: Path = args.out
    out_dir.mkdir(parents=True, exist_ok=True)
    if args.workdir:
        work_root = Path(args.workdir)
        work_root.mkdir(parents=True, exist_ok=True)
    else:
        base = Path("/var/mnt/DiscoAgentic/hdb342-run-work")
        base.mkdir(parents=True, exist_ok=True)
        work_root = Path(tempfile.mkdtemp(prefix="hdb342-", dir=str(base)))
    prior = _prior341_cases()
    receipt: dict[str, Any] = {
        "tarea": "HDB-342",
        "alcance": ("Retirar el velo duplicado bg-black/25 del overlay de la ficha en marco Studio "
                    "(parche 0162): remedida fresca de los 12 casos desktop de ficha del kit R9-28 "
                    "menos la franja de tablero tras la ficha, delta a 390 frente a HDB-341, sonda de "
                    "composicion de velo unico, presentacion panel clasica sin regresion y teclado "
                    "de la ficha de HDB-339 intacto, sobre UN artefacto build-once con el parche 0162"),
        "metodo": {
            "references": "kit matrices/Visual.csv R9-28 verified by SHA; oracle never regenerated from the candidate",
            "pixels": f"fresh re-measurement: delivered-region pixels with max RGB > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%; sheet crop x=[W-980,W) reported separately",
            "regions": "x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (HDB-334 convention)",
            "navigation_seed": "HDB-335 pipeline verbatim: build_seed + placeholders/dependencies/library/ADR alignments + per-copy review preview; owner openers via _prepare_state335",
            "composition_probe": "DOM probe at (300,300): TaskPageLayer wrapper (isolate ancestor of .studio-task-backdrop-fill) class/computed bg/position, backdrop fill computed bg, layer stack",
            "strip_probe": "pixel at (260,300) and whole-strip mean RGB, candidate vs kit reference, from PNG bytes (single veil => equal within raster tolerance)",
            "classic": "Studio navigation off (localStorage hodei.studioNavigation=false), /projects/hod/board?task=<HOD-101>: isolate wrapper must keep bg-black/25 with non-transparent computed bg",
            "keyboard": "hdb339_receipt.keyboard_journeys verbatim: Tab x30 wrap + Escape to opener, Shift+Tab cycle, nested archive-dialog cycle",
            "prior341": "HDB-341 receipt and PNGs read-only; antes-detalle copies byte-identical to the persisted 341 captures",
            "residual": "relaciones-1440 sheet 1.048% (HDB-341, data, class C) declared in product.residual_case; never repainted",
        },
        "not_run": NOT_RUN,
    }
    server: WsServer | None = None
    try:
        visual_rows, manifest = load_visual(kit_root)
        kit_check = verify_references(kit_root, manifest)
        if kit_check["missing"] or kit_check["altered"] or kit_check["checked"] != len(manifest):
            integrity_failures.append("reference verification failed")
        receipt["kit"] = {
            "unique_references": len(manifest), "checked": kit_check["checked"],
            "missing": kit_check["missing"], "altered": kit_check["altered"],
            "reference_manifest_sha256": None,
        }
        receipt["binario"] = binary_fingerprint(Path(binary))
        bo_env = os.environ.get("HDB342_BUILD_ONCE", "")
        bo_path = Path(bo_env) if bo_env else (out_dir / "build-once-receipt.json")
        if bo_path.is_file():
            bo_doc = json.loads(bo_path.read_text(encoding="utf-8"))
            bo_artifact = (bo_doc.get("artifact") or {}).get("sha256")
            receipt["binario"]["build_once_receipt"] = {
                "file": "build-once-receipt.json", "sha256": sha256_file(bo_path),
                "source_sha": bo_doc.get("source_sha"), "artifact_sha256": bo_artifact,
                "artifact_matches": bo_artifact == receipt["binario"].get("sha256"),
            }
            if not receipt["binario"]["build_once_receipt"]["artifact_matches"]:
                integrity_failures.append("build-once artifact mismatch")
            if bo_path.resolve() != (out_dir / "build-once-receipt.json").resolve():
                shutil.copy2(bo_path, out_dir / "build-once-receipt.json")
        else:
            receipt["binario"]["build_once_receipt"] = "NOT_FOUND"
            integrity_failures.append("build-once receipt not found (persisted SHA required)")
        receipt["bundle"] = bundle_fingerprint()
        seed_data = json.loads((kit_root / "referencia" / "pantallas" / "semilla.json").read_text(encoding="utf-8"))
        master = work_root / "master-seed"
        master.mkdir(parents=True, exist_ok=True)
        id_map = build_seed(Path(binary), kit_root, master)
        (master / "id-map.json").write_text(json.dumps(id_map, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        ws_lines = ["projects:"] + [f"  {p.lower()}: {{path: {id_map['projects'][p]['dir']}}}" for p in ("HOD", "PK", "ND")]
        (master / "backlog-workspace.yml").write_text("\n".join(ws_lines) + "\n", encoding="utf-8")
        counts_ok = id_map["board_counts_hod"] == {"Pendiente": 4, "En curso": 3, "Terminada": 3}
        if not counts_ok:
            integrity_failures.append(f"HOD board counts {id_map['board_counts_hod']} != 4/3/3")
        allocated = {r["seed_key"]: r.get("allocated_id") for r in id_map["tasks"]}
        hod_master = master / id_map["projects"]["HOD"]["dir"]
        seed_cli = compare_cli_to_seed(id_map["tasks"], Path(binary), master, seed_data)
        align_conditions: dict[str, Any] = {}
        align_conditions["placeholders"] = _align_placeholders(hod_master)
        align_conditions["dependencies"] = _align_dependencies(master, id_map, seed_data)
        align_conditions["library_folders"] = _seed_library_folders(Path(binary), master, id_map)
        align_conditions["adr_body"] = _seed_adr_body(Path(binary), master, id_map)
        receipt["seed"] = {
            "projects": id_map["projects"], "board_counts_hod": id_map["board_counts_hod"],
            "board_counts_ok": counts_ok, "allocated": allocated, "conditions": align_conditions,
        }
        run_dir = work_root / "run-seed"
        if run_dir.exists():
            shutil.rmtree(run_dir)
        shutil.copytree(master, run_dir)
        _seed_review_preview334(Path(binary), run_dir / id_map["projects"]["HOD"]["dir"], str(allocated["HOD-101"]))
        receipt["seed_cli"] = seed_cli
        if seed_cli.get("mismatches"):
            integrity_failures.append(f"seed CLI agreement failed: {str(seed_cli)[:300]}")
        from playwright.sync_api import sync_playwright
        cases: list[dict[str, Any]] = []
        classic: dict[str, Any] = {}
        journeys: dict[str, Any] = {}
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(args=["--disable-gpu", "--disable-lcd-text"])
            receipt["browser_version"] = browser.version
            server = WsServer(Path(binary), run_dir, work_root / "run-server.log", "/api/workspace")
            if not server.ready():
                integrity_failures.append("capture server did not become ready")
                raise RuntimeError("capture server not ready")
            cases = capture_sheets(browser, server, kit_root, out_dir, allocated, prior)
            classic = classic_probe(browser, server, out_dir, allocated)
            journeys = keyboard_journeys(browser, server, allocated)
            server.stop()
            server = None
            browser.close()
        receipt["antes"] = antes_copies(out_dir)
        receipt["visual"] = {"expected_cases": 18, "cases": cases}
        receipt["classic_panel"] = classic
        receipt["journeys"] = journeys
        receipt["product"] = evaluate_product(cases, classic, journeys)
        structural = structural_errors(receipt)
        receipt["harness_integrity"] = {
            "ok": not integrity_failures and not structural,
            "failures": integrity_failures + structural,
            "repo_status_before_excluding_evidence": _repo_status_excluding_evidence(),
            "mem_available_gib_at_start": round(_mem_available_gib(), 1),
        }
        receipt["receipt_sha256"] = receipt_digest(receipt)
        out_path = out_dir / "receipt.json"
        out_path.write_text(json.dumps(receipt, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"HDB342 product={receipt['product']['verdict']} cases={len(cases)} "
              f"desktop_region_failing={receipt['product']['desktop_region_failing']} "
              f"residual_sheet={receipt['product']['residual_case']['sheet_crop_pct']} "
              f"classic={classic.get('result')} keyboard={receipt['product']['keyboard_results']}")
        print(f"HDB342 receipt={out_path} sha256={receipt['receipt_sha256']}")
        if receipt["harness_integrity"]["ok"] and getattr(args, "strict_product", False) \
                and receipt["product"]["verdict"] != "PASS":
            return 1
        return 0 if receipt["harness_integrity"]["ok"] else 1
    finally:
        if server is not None:
            try:
                server.stop()
            except Exception:
                pass


def _synthetic_case(state: str, width: int, region_pct: float, sheet_pct: float | None) -> dict[str, Any]:
    height = 900 if width == 1440 else 720 if width == 1280 else 844
    bands = {"bands": ([{"band": f"visible-board-strip x=[234,{width - SHEET_W})", "pct": 0.0},
                       {"band": f"sheet x=[{width - SHEET_W},{width})", "pct": sheet_pct or 0.0}]
                      if width > 390 else [{"band": "x-third-1", "pct": 0.0}])}
    return {"state": state, "width": width, "height": height,
            "pct_over_threshold": region_pct, "sheet_crop_pct": sheet_pct,
            "bands": bands,
            "composition_probe": {"panelPresent": True,
                                  "taskLayer": {"cls": "fixed inset-0 isolate ", "bg": "rgba(0, 0, 0, 0)"},
                                  "backdropFill": {"bg": "rgba(17, 27, 55, 0.34)"}},
            "prior341": {"pct_over_threshold": region_pct},
            "delta_vs_hdb341_390": {"pct_over_32": 0.0} if width == 390 else None}


def _synthetic_receipt() -> dict[str, Any]:
    cases = []
    for state in SHEET_STATES:
        for width, height in VIEWPORTS:
            sheet = 1.048 if f"{state}-{width}" == RESIDUAL_CASE else 0.4
            cases.append(_synthetic_case(state, width, 0.4, sheet if width > 390 else None))
    journeys = {"tab_cycle": {"result": "PASS"}, "shift_tab_cycle": {"result": "PASS"},
                "nested_dialog_cycle": {"result": "PASS"}}
    classic = {"result": "PASS",
               "task_layer_with_bg_black_25": {"cls": "absolute inset-0 isolate bg-black/25 dark:bg-black/60",
                                                "bg": "oklab(0 0 0 / 0.25)"}}
    product = evaluate_product(cases, classic, journeys)
    return {
        "visual": {"expected_cases": 18, "cases": cases},
        "binario": {"build_once_receipt": {"file": "build-once-receipt.json", "artifact_matches": True}},
        "product": product, "journeys": journeys, "classic_panel": classic,
        "antes": [{"case": "detalle-1440", "source_sha256": "abc", "copy_sha256": "abc"}],
    }


def self_test() -> int:
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB342 SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}")
        if not ok:
            failures.append(name)

    import copy
    base = _synthetic_receipt()
    base["receipt_sha256"] = receipt_digest(base)
    ok, _ = verify_receipt_object(base)
    expect("receipt-self-hash", ok)
    okf, _ = verify_receipt_object(forge_receipt(base))
    expect("forged-receipt-detected", not okf)
    expect("synthetic-product-pass-with-residual",
           base["product"]["verdict"] == "PASS"
           and base["product"]["residual_case"]["sheet_crop_pct"] == 1.048)
    expect("synthetic-structural-clean", not structural_errors(base), str(structural_errors(base)[:2]))
    # Tampering a desktop sheet pct past budget must fail the product.
    mutant = copy.deepcopy(base)
    for case in mutant["visual"]["cases"]:
        if f"{case['state']}-{case['width']}" == "detalle-1440":
            case["sheet_crop_pct"] = 5.0
    journeys_ok = {"tab_cycle": {"result": "PASS"}, "shift_tab_cycle": {"result": "PASS"},
                   "nested_dialog_cycle": {"result": "PASS"}}
    expect("sheet-breach-detected",
           evaluate_product(mutant["visual"]["cases"], mutant["classic_panel"], journeys_ok)["verdict"] == "FAIL")
    # Double still composed (bg-black/25 in wrapper) must fail composition.
    double_case = _synthetic_case("detalle", 1440, 0.4, 0.4)
    double_case["composition_probe"]["taskLayer"] = {
        "cls": "fixed inset-0 isolate bg-black/25", "bg": "oklab(0 0 0 / 0.25)"}
    expect("double-veil-composition-rejected", not composition_ok(double_case))
    single_case = _synthetic_case("detalle", 1440, 0.4, 0.4)
    expect("single-veil-composition-accepted", composition_ok(single_case))
    # Repainted failing list + rehash must break structural recomputation.
    mutant2 = copy.deepcopy(base)
    mutant2["product"]["desktop_region_failing"] = ["detalle-1440"]
    mutant2["receipt_sha256"] = receipt_digest(mutant2)
    expect("repainted-failing-list-detected", bool(structural_errors(mutant2)))
    # Pixel re-derivation against synthetic PNGs: faithful passes, tampered fails.
    try:
        from PIL import Image as _PILImage
        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            ref_png, cand_png = td_path / "ref.png", td_path / "cand.png"
            _PILImage.new("RGB", (20, 10), (255, 255, 255)).save(ref_png)
            _img = _PILImage.new("RGB", (20, 10), (255, 255, 255))
            _img.putpixel((0, 0), (0, 0, 0))
            _img.save(cand_png)
            true_case = {"state": "detalle", "width": 390, "height": 10,
                         "candidate": "cand.png", "region_box": [0, 0, 20, 10],
                         "pct_over_threshold": 0.5, "pixels_over": 1, "region_pixels": 200,
                         "sheet_crop_pct": None}
            faithful = {"visual": {"cases": [dict(true_case)]}}
            errs_f, checked_f = pixel_rederivation_errors(faithful, td_path, td_path)
            # reference_path falls back to pantallas/detalle-390.png under td; plant it.
            sub = td_path / "referencia" / "pantallas"
            sub.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ref_png, sub / "detalle-390.png")
            errs_f, checked_f = pixel_rederivation_errors(faithful, td_path, td_path)
            expect("pixel-rederive-faithful-pass", not errs_f and checked_f == 1, str(errs_f[:1]))
            tampered_case = dict(true_case)
            tampered_case["pct_over_threshold"] = 1.5
            tampered = {"visual": {"cases": [tampered_case]}}
            errs_t, _ = pixel_rederivation_errors(tampered, td_path, td_path)
            expect("pixel-rederive-tampered-pct-detected", bool(errs_t))
    except Exception as exc:  # noqa: BLE001
        expect("pixel-rederive-faithful-pass", False, f"{type(exc).__name__}: {exc}")
    print(f"HDB342 SELFTEST overall: {'PASS' if not failures else 'FAIL ' + ','.join(failures)}")
    return 0 if not failures else 1


def verify_receipt_file(path: Path, kit_root: Path | None = None) -> int:
    kit_root = Path(kit_root) if kit_root else Path("/tmp/muse-r9-85Tbsb")
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB342 BLOCKED: kit not found at {kit_root} (pass --kit)")
        return 2
    receipt = json.loads(path.read_text(encoding="utf-8"))
    ok, _ = verify_receipt_object(receipt)
    errors = structural_errors(receipt)
    ev_dir = path.parent
    hash_bad: list[str] = []
    for case in (receipt.get("visual") or {}).get("cases") or []:
        png = ev_dir / str(case.get("candidate") or "")
        if case.get("candidate_sha256") and (not png.is_file()
                                             or sha256_file(png) != case["candidate_sha256"]):
            hash_bad.append(_case_key(case))
    classic = receipt.get("classic_panel") or {}
    if classic.get("candidate_sha256"):
        png = ev_dir / str(classic.get("candidate") or "")
        if not png.is_file() or sha256_file(png) != classic["candidate_sha256"]:
            hash_bad.append("classic-detalle-1440")
    for row in receipt.get("antes") or []:
        copy_png = ev_dir / str(row.get("copy") or "")
        if not copy_png.is_file() or sha256_file(copy_png) != row.get("copy_sha256"):
            hash_bad.append(str(row.get("case")))
    if hash_bad:
        errors = errors + [f"candidate hash mismatch: {hash_bad[:6]}"]
    pix_errors, rederived = pixel_rederivation_errors(receipt, ev_dir, kit_root)
    errors = errors + pix_errors
    if not ok:
        print("HDB342 VERIFY FAIL self-hash mismatch")
        return 1
    if errors:
        print(f"{MALFORMED_LABEL}: {errors[:4]}")
        return 1
    product = receipt.get("product") or {}
    print(f"HDB342 VERIFY PASS cases=18 rederived-pixels={rederived} "
          f"product={product.get('verdict')} classic={product.get('classic_result')} "
          f"keyboard={product.get('keyboard_results')}")
    return 0


def default_binary() -> Path | None:
    return _default_binary_308()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=None)
    parser.add_argument("--kit", type=Path, default=Path("/tmp/muse-r9-85Tbsb"))
    parser.add_argument("--out", type=Path,
                        default=REPO_ROOT / "compat" / "evidence" / "hdb-342")
    parser.add_argument("--workdir", type=Path, default=None)
    parser.add_argument("--verify", type=Path, default=None)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--strict-product", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        return self_test()
    if args.verify:
        return verify_receipt_file(args.verify, args.kit)
    return full_run(args)


if __name__ == "__main__":
    raise SystemExit(main())
