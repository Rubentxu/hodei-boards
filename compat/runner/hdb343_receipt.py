#!/usr/bin/env python3
"""Dark-topbar correction evidence harness (HDB-343, patch 0163).

HDB-341 measured the dark state (``oscuro``) with the Studio topbar
served in light white ``rgb(255,255,255)`` despite the active dark
theme: the bar background was the fixed ``#ffffff`` of patch 0038
(``.studio-topbar`` and its buttons in ``studio-topbar.css``) with no
dark variant. The theme travels on the ``.dark`` class of ``<html>``
(``backlog-theme=dark``; ``data-theme`` has 0 occurrences and
``htmlTheme=null`` in the HDB-341 probes), and the dark values already
exist in ``.dark .studio-settings-root`` (patch 0046:
``--studio-paper:#1c2537``, exactly the kit reference topbar colour
``(28,37,55)``). The top strip contributed 6,651 / 8,311 / 11,682
points of the 7,775 / 9,499 / 14,804 % dark-region excess at
1440 / 1280 / 390 (mobile bar wraps to ~y=99).

Patch 0163 adds ``--studio-topbar-paper`` (``#ffffff`` in light, so
light is unchanged) and redefines the ``--studio-topbar-*`` tokens
under ``.dark .studio-topbar`` with the already-versioned dark values
(paper ``#1c2537``, line ``#36425a``, ink ``#f2f5ff``, tint
``#342f59``, accent ``#b8afff``); bar and button backgrounds consume
``var(--studio-topbar-paper)`` like the prototype ``#topbar`` uses
``var(--paper)``. This harness re-measures, on ONE build-once artifact:

- ``oscuro`` at 1440x900 / 1280x720 / 390x844 fresh against the kit:
  computed topbar style (background, paper token, ``.dark`` on
  ``<html>``, ``data-theme`` absent), delivered-region pixels, top
  strip pixels (y<60 desktop, y<99 mobile) and strip sample pixels;
- the same strip measured on the persisted HDB-341 captures as the
  declared before-row (copies ``antes-oscuro-*.png`` byte-identical);
- light ``settings`` at 1440: computed topbar style must keep the
  white background and the region percentage must not drift from
  HDB-341 (no light regression);
- an additional dark surface sharing the bar (board ``/projects/hod/
  board`` in dark at 1440): computed style plus strip pixel samples.

Honest expectation (goldfish on HDB-341): after the fix ``oscuro``
stays DIFERENCIA on the residual served-data excess (1,124 / 1,188 /
3,122 points). The fix closes the top-strip sub-defect only; no
verdict is repainted. References are the kit oracle, verified by SHA
and never regenerated from the candidate. HDB-341 evidence is
read-only historical input.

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
from hdb339_receipt import pixel_delta_between  # noqa: E402

PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
PIXEL_PCT_TOLERANCE_PP = 0.001
MALFORMED_LABEL = "MALFORMED-REPAINTED EVIDENCE"
VIEWPORTS = [(1440, 900), (1280, 720), (390, 844)]
DARK_BG = "rgb(28, 37, 55)"
DARK_PAPER = "#1c2537"
DARK_RGB = (28, 37, 55)
LIGHT_BG = "rgb(255, 255, 255)"
LIGHT_PAPER = "#ffffff"
STRIP_HEIGHT = {1440: 60, 1280: 60, 390: 99}
STRIP_TOLERANCE_PP = 0.75
RESIDUAL_EXPECTED_PP = {1440: 1.124, 1280: 1.188, 390: 3.122}
LIGHT_DRIFT_TOLERANCE_PP = 0.1
SAMPLE_TOLERANCE_RGB = 2
PRIOR341_RECEIPT = REPO_ROOT / "compat" / "evidence" / "hdb-341" / "receipt.json"
PRIOR341_DIR = REPO_ROOT / "compat" / "evidence" / "hdb-341"
OSCURO_KEYS = [f"oscuro-{w}" for w, _ in VIEWPORTS]

NOT_RUN = [
    {
        "item": "Lector de pantalla real (recorrido hablado)",
        "cause": "Sin canal de captura de voz en el arnes headless (Orca presente, no conducido sobre Chromium headless; misma causa que HDB-334/HDB-339/HDB-340/HDB-342).",
        "substitute": "Inventario DOM de la cabecera (testid studio-topbar, botones y tokens computados) registrado en las sondas de este arnes.",
    },
    {
        "item": "Pintura en pixeles del anillo de foco",
        "cause": "El parche 0163 es solo CSS de color de fondo/tokens en la cabecera; el foco no se toco y sus pixeles no se segmentan por control.",
        "substitute": "El JS del bundle es byte-identico al de HDB-342 (sha256 en el README de evidencia); las secuencias de teclado de HDB-339 no se re-ejecutan porque el cambio no toca JS ni foco.",
    },
    {
        "item": "Navegador real fuera de Chromium headless",
        "cause": "Solo Chromium headless via Playwright ejercitado; ningun Safari/Firefox reclamado.",
        "substitute": "Estilo computado y pixeles de captura en Chromium headless.",
    },
    {
        "item": "Revision independiente en frio del parche 0163",
        "cause": "El alcance lo fijo el dictamen goldfish de HDB-341 (clase .dark, tokens --studio-*, fondo #1c2537); una re-revision independiente del propio 0163 no se ha ejecutado en esta tarea.",
        "substitute": "Remedida de pixeles contra el kit con re-derivacion en --verify y sondas de estilo computado fresco.",
    },
    {
        "item": "cargo test del workspace completo",
        "cause": "Fuera del alcance por disciplina de memoria: solo el focal capability_traversal -j2.",
        "substitute": "Focal capability_traversal persistido a 163 en capability-traversal.txt.",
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
            "candidate_sha256": case.get("candidate_sha256"),
            "receipt_sha256": sha256_file(PRIOR341_RECEIPT),
        }
    return out


TOPBAR_PROBE_JS = """() => {
  const el = document.querySelector('[data-testid="studio-topbar"]');
  const html = document.documentElement;
  if (!el) return {present: false, htmlClass: html.className,
    htmlThemeAttr: html.getAttribute('data-theme')};
  const cs = getComputedStyle(el);
  const r = el.getBoundingClientRect();
  const btn = el.querySelector('button:not(.studio-topbar-flat)') || el.querySelector('.studio-topbar-settings') || el.querySelector('button');
  const bcs = btn ? getComputedStyle(btn) : null;
  return {present: true, htmlClass: html.className,
    htmlThemeAttr: html.getAttribute('data-theme'),
    className: String(el.className),
    backgroundColor: cs.backgroundColor, color: cs.color,
    borderBottomColor: cs.borderBottomColor,
    paperToken: cs.getPropertyValue('--studio-topbar-paper').trim(),
    inkToken: cs.getPropertyValue('--studio-topbar-ink').trim(),
    lineToken: cs.getPropertyValue('--studio-topbar-line').trim(),
    tintToken: cs.getPropertyValue('--studio-topbar-tint').trim(),
    accentToken: cs.getPropertyValue('--studio-topbar-accent').trim(),
    rect: [Math.round(r.x), Math.round(r.y), Math.round(r.width), Math.round(r.height)],
    buttonBackgroundColor: bcs ? bcs.backgroundColor : null,
    buttonColor: bcs ? bcs.color : null};
}"""


def _norm_color(value: Any) -> str:
    return str(value or "").strip().lower().replace(" ", "")


def _paper_is(token: Any, expected_hex: str, expected_rgb: str) -> bool:
    def canon(value: str) -> str:
        norm = _norm_color(value)
        return "#ffffff" if norm == "#fff" else norm
    return canon(str(token or "")) in {canon(expected_hex), canon(expected_rgb)}


def topbar_dark_ok(probe: dict[str, Any]) -> bool:
    """Dark bar: computed bg is the dark paper token under .dark class."""
    if not probe.get("present"):
        return False
    classes = str(probe.get("htmlClass") or "").split()
    return bool(
        "dark" in classes
        and _norm_color(probe.get("backgroundColor")) == _norm_color(DARK_BG)
        and _paper_is(probe.get("paperToken"), DARK_PAPER, DARK_BG))


def topbar_light_ok(probe: dict[str, Any]) -> bool:
    """Light bar: computed bg stays the previous white paper token."""
    if not probe.get("present"):
        return False
    classes = str(probe.get("htmlClass") or "").split()
    return bool(
        "dark" not in classes
        and _norm_color(probe.get("backgroundColor")) == _norm_color(LIGHT_BG)
        and _paper_is(probe.get("paperToken"), LIGHT_PAPER, LIGHT_BG))


def reference_path(kit_root: Path, state: str, width: int) -> Path:
    for sub in ("pantallas", "estados"):
        cand = kit_root / "referencia" / sub / f"{state}-{width}.png"
        if cand.is_file():
            return cand
    return kit_root / "referencia" / "pantallas" / f"{state}-{width}.png"


def strip_sample_points(width: int, strip_h: int) -> list[tuple[int, int]]:
    points = [(width // 3, 4), (width // 2, 4), ((2 * width) // 3, 4),
              (width // 2, strip_h - 1)]
    seen: list[tuple[int, int]] = []
    for pt in points:
        if 0 <= pt[0] < width and pt not in seen:
            seen.append(pt)
    return seen


def strip_metrics(reference: Path, candidate: Path,
                  box: tuple[int, int, int, int], width: int) -> dict[str, Any]:
    """Top-strip pixels over budget plus pure-background sample points."""
    from PIL import Image
    import numpy as np
    ref = np.asarray(Image.open(reference).convert("RGB")).astype(int)
    cand = np.asarray(Image.open(candidate).convert("RGB")).astype(int)
    x0, y0, x1, y1 = box
    strip_h = STRIP_HEIGHT[width]
    diff = np.abs(ref[y0:y1, x0:x1] - cand[y0:y1, x0:x1]).max(axis=2) > PIXEL_THRESHOLD_RGB
    strip = diff[:strip_h]
    region_pixels = int(diff.size)
    samples = []
    for sx, sy in strip_sample_points(width, strip_h):
        r_rgb = [int(v) for v in ref[sy, sx]]
        c_rgb = [int(v) for v in cand[sy, sx]]
        samples.append({
            "x": sx, "y": sy,
            "reference_rgb": r_rgb, "candidate_rgb": c_rgb,
            "max_delta": int(max(abs(a - b) for a, b in zip(r_rgb, c_rgb))),
        })
    return {
        "strip_height": strip_h,
        "strip_pixels_over": int(strip.sum()),
        "strip_region_pixels": int(strip.size),
        "strip_pct_of_region": round(float(strip.sum()) / region_pixels * 100.0, 3) if region_pixels else 0.0,
        "strip_internal_pct": round(float(strip.mean() * 100.0), 3) if strip.size else 0.0,
        "sample_points": samples,
        "sample_max_delta": max((s["max_delta"] for s in samples), default=0),
    }


def _dark_init(theme: str) -> str:
    return ("try { localStorage.setItem('hodei.studioNavigation', 'on'); "
            "localStorage.setItem('hodei-local-actor', 'Ilargia'); "
            f"localStorage.setItem('backlog-theme', '{theme}'); "
            "localStorage.setItem('hodei.taskDensity', 'comfortable'); } catch (e) {}")


def capture_oscuro(browser: Any, server: WsServer, kit_root: Path,
                   out_dir: Path, allocated: dict[str, Any]) -> list[dict[str, Any]]:
    """Fresh dark captures (HDB-335 navigation, dark theme init of 341)."""
    cases: list[dict[str, Any]] = []
    for width, height in VIEWPORTS:
        ctx = browser.new_context(
            viewport={"width": width, "height": height}, locale="en-US",
            timezone_id="Europe/Madrid", color_scheme="light")
        ctx.add_init_script(_dark_init("dark"))
        page = ctx.new_page()
        reference = reference_path(kit_root, "oscuro", width)
        box = region_box("oscuro", width, height)
        inherited = inherited_edge_flat335("oscuro", width)
        tol = edge_tolerance(width)
        key = f"oscuro-{width}"
        case: dict[str, Any] = {
            "state": "oscuro", "width": width, "height": height,
            "reference": str(reference.relative_to(kit_root)) if reference.is_file() else str(reference),
            "reference_sha256_expected": sha256_file(reference) if reference.is_file() else None,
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
            "expected_residual_pp": RESIDUAL_EXPECTED_PP[width],
        }
        try:
            try:
                page.clock.set_fixed_time(FIXED_TIME_UTC)
            except Exception:
                pass
            _prepare_state335(page, server, "oscuro", allocated)
            try:
                case["topbar_probe"] = page.evaluate(TOPBAR_PROBE_JS)
            except Exception as exc:  # noqa: BLE001
                case["topbar_probe"] = {"error": f"{type(exc).__name__}: {str(exc)[:200]}"}
            page.evaluate("document.fonts.ready")
            shot = out_dir / f"oscuro-{width}.png"
            page.screenshot(path=str(shot), animations="disabled")
            pixels = pixel_compare334(reference, shot, box)
            strip = strip_metrics(reference, shot, box, width)
            prior_png = PRIOR341_DIR / f"oscuro-{width}.png"
            prior_strip = None
            prior_pct = None
            if prior_png.is_file():
                prior_strip = strip_metrics(reference, prior_png, box, width)
                prior_pixels = pixel_compare334(reference, prior_png, box)
                prior_pct = prior_pixels.get("pct_over_threshold")
            case.update({
                "verdict": pixels.get("verdict"),
                "pct_over_threshold": pixels.get("pct_over_threshold"),
                "pixels_over": pixels.get("pixels_over"),
                "region_pixels": pixels.get("region_pixels"),
                "outlier_bbox": pixels.get("outlier_bbox"),
                "strip_after": strip,
                "prior341_pct": prior_pct,
                "prior341_strip": prior_strip,
                "candidate": shot.name,
                "candidate_sha256": sha256_file(shot),
            })
            if isinstance(prior_pct, (int, float)) and isinstance(pixels.get("pct_over_threshold"), (int, float)):
                case["drop_pp_vs_hdb341"] = round(float(prior_pct) - float(pixels["pct_over_threshold"]), 3)
        except Exception as exc:  # noqa: BLE001
            case.update({"verdict": "NOT_RUN",
                         "capture_error": f"{type(exc).__name__}: {str(exc)[:300]}"})
        cases.append(case)
        page.close()
        ctx.close()
    return cases


def capture_light(browser: Any, server: WsServer, kit_root: Path,
                  out_dir: Path, allocated: dict[str, Any],
                  prior: dict[str, dict[str, Any]]) -> dict[str, Any]:
    """Light settings at 1440: bar must keep white; region must not drift."""
    width, height = 1440, 900
    ctx = browser.new_context(
        viewport={"width": width, "height": height}, locale="en-US",
        timezone_id="Europe/Madrid", color_scheme="light")
    ctx.add_init_script(_dark_init("light"))
    page = ctx.new_page()
    reference = reference_path(kit_root, "settings", width)
    box = region_box("settings", width, height)
    case: dict[str, Any] = {
        "state": "settings", "width": width, "height": height,
        "reference": str(reference.relative_to(kit_root)) if reference.is_file() else str(reference),
        "region_box": list(box),
        "prior341": prior.get("settings-1440"),
    }
    try:
        try:
            page.clock.set_fixed_time(FIXED_TIME_UTC)
        except Exception:
            pass
        _prepare_state335(page, server, "settings", allocated)
        try:
            case["topbar_probe"] = page.evaluate(TOPBAR_PROBE_JS)
        except Exception as exc:  # noqa: BLE001
            case["topbar_probe"] = {"error": f"{type(exc).__name__}: {str(exc)[:200]}"}
        page.evaluate("document.fonts.ready")
        shot = out_dir / "settings-claro-1440.png"
        page.screenshot(path=str(shot), animations="disabled")
        pixels = pixel_compare334(reference, shot, box)
        case.update({
            "verdict": pixels.get("verdict"),
            "pct_over_threshold": pixels.get("pct_over_threshold"),
            "pixels_over": pixels.get("pixels_over"),
            "region_pixels": pixels.get("region_pixels"),
            "candidate": shot.name,
            "candidate_sha256": sha256_file(shot),
        })
        before = PRIOR341_DIR / "settings-1440.png"
        if before.is_file():
            delta = pixel_delta_between(before, shot, box)
            delta["before_file"] = "compat/evidence/hdb-341/settings-1440.png"
            delta["before_sha256"] = sha256_file(before)
            case["delta_vs_hdb341"] = delta
        prior_pct = (case.get("prior341") or {}).get("pct_over_threshold")
        fresh_pct = pixels.get("pct_over_threshold")
        if isinstance(prior_pct, (int, float)) and isinstance(fresh_pct, (int, float)):
            case["region_pct_drift_vs_hdb341_pp"] = round(abs(float(fresh_pct) - float(prior_pct)), 3)
    except Exception as exc:  # noqa: BLE001
        case.update({"verdict": "NOT_RUN",
                     "capture_error": f"{type(exc).__name__}: {str(exc)[:300]}"})
    page.close()
    ctx.close()
    return case


def capture_extra_dark_board(browser: Any, server: WsServer,
                             out_dir: Path) -> dict[str, Any]:
    """Additional dark surface sharing the bar: board at 1440 in dark."""
    width, height = 1440, 900
    ctx = browser.new_context(
        viewport={"width": width, "height": height}, locale="en-US",
        timezone_id="Europe/Madrid", color_scheme="light")
    ctx.add_init_script(_dark_init("dark"))
    page = ctx.new_page()
    result: dict[str, Any] = {"state": "tablero-oscuro", "width": width, "height": height,
                              "url": "/projects/hod/board"}
    try:
        try:
            page.clock.set_fixed_time(FIXED_TIME_UTC)
        except Exception:
            pass
        page.goto(server.address + "/projects/hod/board")
        page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
        page.wait_for_selector('[data-testid="studio-topbar"]', timeout=30000)
        page.wait_for_timeout(900)
        try:
            result["topbar_probe"] = page.evaluate(TOPBAR_PROBE_JS)
        except Exception as exc:  # noqa: BLE001
            result["topbar_probe"] = {"error": f"{type(exc).__name__}: {str(exc)[:200]}"}
        page.evaluate("document.fonts.ready")
        shot = out_dir / "tablero-oscuro-1440.png"
        page.screenshot(path=str(shot), animations="disabled")
        result["candidate"] = shot.name
        result["candidate_sha256"] = sha256_file(shot)
        from PIL import Image
        import numpy as np
        img = np.asarray(Image.open(shot).convert("RGB")).astype(int)
        samples = []
        # Pure-background row only (y=4): the strip border row carries
        # the line colour, not the paper colour, so it is excluded here.
        for sx, sy in [(width // 3, 4), (width // 2, 4), ((2 * width) // 3, 4)]:
            samples.append({"x": sx, "y": sy,
                            "candidate_rgb": [int(v) for v in img[sy, sx]]})
        result["strip_samples"] = samples
        result["result"] = "PASS" if topbar_dark_ok(result.get("topbar_probe") or {}) else "FAIL"
    except Exception as exc:  # noqa: BLE001
        result["result"] = "FAIL"
        result["error"] = f"{type(exc).__name__}: {str(exc)[:300]}"
    finally:
        page.close()
        ctx.close()
    return result


def antes_copies(out_dir: Path) -> list[dict[str, Any]]:
    """Copy HDB-341 persisted oscuro captures as declared before-row."""
    rows = []
    for width in (1440, 1280, 390):
        src = PRIOR341_DIR / f"oscuro-{width}.png"
        dst = out_dir / f"antes-oscuro-{width}.png"
        if src.is_file():
            shutil.copy2(src, dst)
            rows.append({"case": f"oscuro-{width}", "source": f"compat/evidence/hdb-341/oscuro-{width}.png",
                         "source_sha256": sha256_file(src), "copy": dst.name,
                         "copy_sha256": sha256_file(dst)})
        else:
            rows.append({"case": f"oscuro-{width}", "source": f"compat/evidence/hdb-341/oscuro-{width}.png",
                         "source_sha256": None, "copy": dst.name, "copy_sha256": None})
    return rows


def _case_key(case: dict[str, Any]) -> str:
    return f"{case.get('state')}-{case.get('width')}"


def _strip_points(case: dict[str, Any]) -> float | None:
    value = (case.get("strip_after") or {}).get("strip_pct_of_region")
    return float(value) if isinstance(value, (int, float)) else None


def evaluate_product(oscuro_cases: list[dict[str, Any]], light_case: dict[str, Any],
                     extra: dict[str, Any]) -> dict[str, Any]:
    by_key = {_case_key(c): c for c in oscuro_cases}
    topbar_dark_failing = [k for k in OSCURO_KEYS
                           if not topbar_dark_ok((by_key.get(k) or {}).get("topbar_probe") or {})]
    strip_failing = []
    residual_failing = []
    residual_cases = []
    for key in OSCURO_KEYS:
        case = by_key.get(key) or {}
        points = _strip_points(case)
        if points is None or points > STRIP_TOLERANCE_PP:
            strip_failing.append(key)
        pct = case.get("pct_over_threshold")
        expected = case.get("expected_residual_pp")
        verdict_expected = ("REQUIERE_REVISION"
                            if isinstance(pct, (int, float)) and float(pct) <= MAX_PCT_OVER
                            else "DIFERENCIA")
        delta_expected = None
        if isinstance(pct, (int, float)) and isinstance(expected, (int, float)):
            delta_expected = round(float(pct) - float(expected), 3)
            if delta_expected > STRIP_TOLERANCE_PP:
                residual_failing.append(key)
        elif pct is None:
            residual_failing.append(key)
        residual_cases.append({
            "case": key,
            "region_pct": pct,
            "expected_residual_pp": expected,
            "delta_vs_expected_pp": delta_expected,
            "recorded_verdict": case.get("verdict"),
            "verdict_by_pixels": verdict_expected,
            "verdict": ("DIFERENCIA (residual de dato de HDB-341, declarado; no repintado)"
                        if verdict_expected == "DIFERENCIA" else verdict_expected),
            "prior341_pct": case.get("prior341_pct"),
            "prior341_strip_pp": (case.get("prior341_strip") or {}).get("strip_pct_of_region"),
            "strip_pp_after": points,
            "drop_pp_vs_hdb341": case.get("drop_pp_vs_hdb341"),
        })
    light_probe_ok = topbar_light_ok((light_case.get("topbar_probe") or {}))
    drift = light_case.get("region_pct_drift_vs_hdb341_pp")
    light_ok = bool(light_probe_ok and isinstance(drift, (int, float))
                    and float(drift) <= LIGHT_DRIFT_TOLERANCE_PP)
    extra_probe_ok = topbar_dark_ok((extra.get("topbar_probe") or {}))
    samples = extra.get("strip_samples") or []
    sample_max_delta = None
    if samples:
        sample_max_delta = max(
            max(abs(int(c) - ref) for c, ref in zip(s["candidate_rgb"], DARK_RGB))
            for s in samples)
    extra_ok = bool(extra_probe_ok and sample_max_delta is not None
                    and sample_max_delta <= SAMPLE_TOLERANCE_RGB)
    ok = (not topbar_dark_failing and not strip_failing and not residual_failing
          and light_ok and extra_ok)
    return {
        "verdict": "PASS" if ok else "FAIL",
        "topbar_dark_failing": topbar_dark_failing,
        "strip_failing": strip_failing,
        "residual_failing": residual_failing,
        "residual_cases": residual_cases,
        "light": {
            "result": "PASS" if light_ok else "FAIL",
            "probe_ok": light_probe_ok,
            "region_pct": light_case.get("pct_over_threshold"),
            "prior341_pct": (light_case.get("prior341") or {}).get("pct_over_threshold"),
            "region_pct_drift_vs_hdb341_pp": drift,
            "delta_vs_hdb341_pct_over_32": (light_case.get("delta_vs_hdb341") or {}).get("pct_over_32"),
        },
        "extra_dark_board": {
            "result": "PASS" if extra_ok else "FAIL",
            "probe_ok": extra_probe_ok,
            "sample_max_delta_vs_dark_paper": sample_max_delta,
        },
        "criteria": {
            "topbar_dark": f"computed backgroundColor == {DARK_BG} and --studio-topbar-paper == {DARK_PAPER} with .dark on <html> (data-theme absent)",
            "strip_closed_pp": STRIP_TOLERANCE_PP,
            "residual": f"fresh region pct <= goldfish expected residual + {STRIP_TOLERANCE_PP} pp per size; residual verdict stays DIFERENCIA",
            "light": f"computed backgroundColor == {LIGHT_BG} and region pct drift vs HDB-341 <= {LIGHT_DRIFT_TOLERANCE_PP} pp",
            "extra": f"board dark probe dark and strip samples within {SAMPLE_TOLERANCE_RGB} RGB of {DARK_RGB}",
        },
    }


def structural_errors(receipt: dict[str, Any]) -> list[str]:
    errors: list[str] = []
    oscuro = (receipt.get("visual") or {}).get("oscuro_cases") or []
    keys = sorted(_case_key(c) for c in oscuro)
    if keys != sorted(OSCURO_KEYS):
        errors.append(f"visual inventory violated: {keys} != expected oscuro cases")
    bo = (receipt.get("binario") or {}).get("build_once_receipt")
    if bo in (None, "NOT_FOUND") or not isinstance(bo, dict) or not bo.get("artifact_matches"):
        errors.append("binario.build_once_receipt violated: persisted build-once with matching artifact required")
    light = (receipt.get("visual") or {}).get("light_case") or {}
    extra = receipt.get("extra_dark") or {}
    recomputed = evaluate_product(oscuro, light, extra)
    product = receipt.get("product") or {}
    for field in ("verdict", "topbar_dark_failing", "strip_failing", "residual_failing"):
        if product.get(field) != recomputed.get(field):
            errors.append(
                f"product.{field} violated: recorded {product.get(field)!r} != recomputed {recomputed.get(field)!r}")
    if (product.get("light") or {}).get("result") != (recomputed.get("light") or {}).get("result"):
        errors.append("product.light.result violated: recorded != recomputed from persisted probe/drift")
    if (product.get("extra_dark_board") or {}).get("result") != (recomputed.get("extra_dark_board") or {}).get("result"):
        errors.append("product.extra_dark_board.result violated: recorded != recomputed from persisted probe/samples")
    recorded_residual = {r.get("case"): r for r in product.get("residual_cases") or []}
    for row in recomputed.get("residual_cases") or []:
        rec = recorded_residual.get(row["case"]) or {}
        if rec.get("region_pct") != row["region_pct"] or rec.get("verdict_by_pixels") != row["verdict_by_pixels"]:
            errors.append(f"product.residual_cases[{row['case']}] violated: recorded row != recomputed row")
    for row in receipt.get("antes") or []:
        if row.get("source_sha256") != row.get("copy_sha256") or not row.get("source_sha256"):
            errors.append(f"antes copy violated for {row.get('case')}: copy sha != source sha")
    return errors


def pixel_rederivation_errors(receipt: dict[str, Any], ev_dir: Path,
                              kit_root: Path) -> tuple[list[str], int]:
    """Re-derive region/strip pcts from persisted PNGs vs the kit."""
    errors: list[str] = []
    checked = 0
    visual = receipt.get("visual") or {}
    for case in visual.get("oscuro_cases") or []:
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
        box_t = tuple(int(v) for v in box)
        res = pixel_compare334(ref, cand, box_t)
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
        strip = strip_metrics(ref, cand, box_t, int(case["width"]))
        recorded_strip = (case.get("strip_after") or {}).get("strip_pct_of_region")
        if recorded_strip is None or abs(float(strip["strip_pct_of_region"]) - float(recorded_strip)) > PIXEL_PCT_TOLERANCE_PP + 1e-9:
            errors.append(f"strip mismatch {key}: recorded {recorded_strip} vs re-derived {strip['strip_pct_of_region']}")
        if strip["sample_max_delta"] != (case.get("strip_after") or {}).get("sample_max_delta"):
            errors.append(f"strip samples mismatch {key}")
    light = visual.get("light_case") or {}
    if light.get("pct_over_threshold") is not None:
        cand = ev_dir / str(light.get("candidate") or "")
        ref = reference_path(kit_root, "settings", 1440)
        box = light.get("region_box")
        if not cand.is_file() or not ref.is_file() or not (isinstance(box, list) and len(box) == 4):
            errors.append("pixel re-derivation unavailable settings-claro-1440: candidate/kit/box missing")
        else:
            res = pixel_compare334(ref, cand, tuple(int(v) for v in box))
            checked += 1
            if res.get("pct_over_threshold") is None or abs(float(res["pct_over_threshold"]) - float(light["pct_over_threshold"])) > PIXEL_PCT_TOLERANCE_PP + 1e-9:
                errors.append(f"pixel pct mismatch settings-claro-1440: recorded {light['pct_over_threshold']} vs re-derived {res.get('pct_over_threshold')}")
            before = PRIOR341_DIR / "settings-1440.png"
            recorded_delta = (light.get("delta_vs_hdb341") or {}).get("pct_over_32")
            if before.is_file() and recorded_delta is not None:
                delta = pixel_delta_between(before, cand, tuple(int(v) for v in box))
                if delta.get("pct_over_32") != recorded_delta:
                    errors.append(f"light delta mismatch settings-claro-1440: recorded {recorded_delta} vs re-derived {delta.get('pct_over_32')}")
    return errors, checked


def _repo_status_excluding_evidence() -> str:
    proc = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "status", "--porcelain"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False)
    raw = proc.stdout if proc.returncode == 0 else ""
    lines = [line for line in raw.splitlines() if "compat/evidence/hdb-343" not in line
             and "compat/runner/hdb343" not in line]
    return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary or default_binary()
    kit_root: Path = args.kit
    if not binary or not Path(binary).is_file():
        print("HDB343 BLOCKED: release binary not found (build it or pass --binary)")
        return 2
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB343 BLOCKED: kit not found at {kit_root} (pass --kit)")
        return 2
    if _mem_available_gib() < 20.0:
        print(f"HDB343 BLOCKED: MemAvailable {_mem_available_gib():.1f} GiB < 20 GiB")
        return 2
    try:
        from playwright.sync_api import sync_playwright  # noqa: F401
    except Exception as exc:  # noqa: BLE001
        print(f"HDB343 BLOCKED: playwright unavailable: {exc}")
        return 2
    integrity_failures: list[str] = []
    out_dir: Path = args.out
    out_dir.mkdir(parents=True, exist_ok=True)
    if args.workdir:
        work_root = Path(args.workdir)
        work_root.mkdir(parents=True, exist_ok=True)
    else:
        base = Path("/var/mnt/DiscoAgentic/hdb343-run-work")
        base.mkdir(parents=True, exist_ok=True)
        work_root = Path(tempfile.mkdtemp(prefix="hdb343-", dir=str(base)))
    prior = _prior341_cases()
    receipt: dict[str, Any] = {
        "tarea": "HDB-343",
        "alcance": ("Tematizar el topbar Studio con la clase .dark y tokens studio en modo oscuro "
                    "(parche 0163): remedida fresca del estado oscuro del kit R9-28 a 1440/1280/390 "
                    "con sonda de estilo computado y franja superior, fila antes de HDB-341, tema "
                    "claro sin regresion en settings-1440 y una superficie oscura adicional "
                    "(tablero) sobre UN artefacto build-once con el parche 0163"),
        "metodo": {
            "references": "kit matrices/Visual.csv R9-28 verified by SHA; oracle never regenerated from the candidate",
            "pixels": f"fresh re-measurement: delivered-region pixels with max RGB > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%; oscuro residual stays DIFERENCIA (declared, not repainted)",
            "regions": "x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (HDB-334 convention)",
            "navigation_seed": "HDB-335 pipeline verbatim: build_seed + placeholders/dependencies/library/ADR alignments + per-copy review preview; oscuro/settings via _prepare_state335",
            "theme": "dark via localStorage backlog-theme=dark + hodei.taskDensity=comfortable (HDB-341/335 init verbatim; theme travels on the .dark class of <html>, data-theme absent); light via backlog-theme=light",
            "topbar_probe": "getComputedStyle of [data-testid=studio-topbar] (backgroundColor, --studio-topbar-paper/ink/line tokens, border colour, button background) plus html class/data-theme",
            "strip": f"top strip y<60 (desktop) / y<99 (mobile) inside the region: pixels over budget as points of the region, before (HDB-341 PNGs) vs after; sample points on the pure-background row and the border row",
            "light": f"settings light at 1440: computed background must stay {LIGHT_BG}/{LIGHT_PAPER}; region pct drift vs HDB-341 <= {LIGHT_DRIFT_TOLERANCE_PP} pp and pixel delta vs the 341 PNG recorded",
            "extra": "board at 1440 in dark sharing the bar: computed probe plus strip sample pixels vs the dark paper on the persisted capture",
            "prior341": "HDB-341 receipt and PNGs read-only; antes-oscuro copies byte-identical to the persisted 341 captures; strip-before re-derived from those PNGs vs the kit",
            "residual": "oscuro stays DIFERENCIA on the served-data residual (goldfish 1,124/1,188/3,122 pp); product PASS means only the top-strip sub-defect closed within tolerance, residual declared per size",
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
        bo_env = os.environ.get("HDB343_BUILD_ONCE", "")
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
        light_case: dict[str, Any] = {}
        extra: dict[str, Any] = {}
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(args=["--disable-gpu", "--disable-lcd-text"])
            receipt["browser_version"] = browser.version
            server = WsServer(Path(binary), run_dir, work_root / "run-server.log", "/api/workspace")
            if not server.ready():
                integrity_failures.append("capture server did not become ready")
                raise RuntimeError("capture server not ready")
            cases = capture_oscuro(browser, server, kit_root, out_dir, allocated)
            light_case = capture_light(browser, server, kit_root, out_dir, allocated, prior)
            extra = capture_extra_dark_board(browser, server, out_dir)
            server.stop()
            server = None
            browser.close()
        receipt["antes"] = antes_copies(out_dir)
        receipt["visual"] = {"oscuro_cases": cases, "light_case": light_case,
                             "light_reference": "referencia/estados/settings-1440.png"}
        receipt["extra_dark"] = extra
        receipt["product"] = evaluate_product(cases, light_case, extra)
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
        print(f"HDB343 product={receipt['product']['verdict']} oscuro_cases={len(cases)} "
              f"dark_failing={receipt['product']['topbar_dark_failing']} "
              f"strip_failing={receipt['product']['strip_failing']} "
              f"residual_failing={receipt['product']['residual_failing']} "
              f"light={receipt['product']['light']['result']} extra={extra.get('result')}")
        for row in receipt["product"]["residual_cases"]:
            print(f"HDB343 {row['case']} region={row['region_pct']} expected_residual={row['expected_residual_pp']} "
                  f"strip_after={row['strip_pp_after']} strip_before={row['prior341_strip_pp']} verdict={row['verdict_by_pixels']}")
        print(f"HDB343 receipt={out_path} sha256={receipt['receipt_sha256']}")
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


def _dark_probe(bg: str = DARK_BG, paper: str = DARK_PAPER) -> dict[str, Any]:
    return {"present": True, "htmlClass": "dark", "htmlThemeAttr": None,
            "backgroundColor": bg, "color": "rgb(242, 245, 255)",
            "borderBottomColor": "rgb(54, 66, 90)", "paperToken": paper,
            "inkToken": "#f2f5ff", "lineToken": "#36425a",
            "buttonBackgroundColor": bg}


def _light_probe() -> dict[str, Any]:
    return {"present": True, "htmlClass": "", "htmlThemeAttr": None,
            "backgroundColor": LIGHT_BG, "color": "rgb(23, 34, 57)",
            "borderBottomColor": "rgb(223, 227, 237)", "paperToken": LIGHT_PAPER,
            "inkToken": "#172239", "lineToken": "#dfe3ed",
            "buttonBackgroundColor": LIGHT_BG}


def _synthetic_oscuro(width: int, region_pct: float, strip_pp: float,
                      probe: dict[str, Any] | None = None) -> dict[str, Any]:
    height = 900 if width == 1440 else 720 if width == 1280 else 844
    return {"state": "oscuro", "width": width, "height": height,
            "pct_over_threshold": region_pct, "verdict": "DIFERENCIA",
            "expected_residual_pp": RESIDUAL_EXPECTED_PP[width],
            "prior341_pct": region_pct + STRIP_TOLERANCE_PP,
            "prior341_strip": {"strip_pct_of_region": 6.651},
            "strip_after": {"strip_pct_of_region": strip_pp, "sample_max_delta": 0},
            "topbar_probe": probe if probe is not None else _dark_probe()}


def _synthetic_receipt() -> dict[str, Any]:
    cases = [_synthetic_oscuro(w, RESIDUAL_EXPECTED_PP[w] + 0.1, 0.1)
             for w, _ in VIEWPORTS]
    light = {"state": "settings", "width": 1440, "height": 900,
             "pct_over_threshold": 1.13, "topbar_probe": _light_probe(),
             "prior341": {"pct_over_threshold": 1.13},
             "region_pct_drift_vs_hdb341_pp": 0.0,
             "delta_vs_hdb341": {"pct_over_32": 0.0}}
    extra = {"state": "tablero-oscuro", "width": 1440, "height": 900,
             "topbar_probe": _dark_probe(), "result": "PASS",
             "strip_samples": [{"x": 480, "y": 4, "candidate_rgb": list(DARK_RGB)}]}
    return {
        "visual": {"oscuro_cases": cases, "light_case": light},
        "extra_dark": extra,
        "binario": {"build_once_receipt": {"file": "build-once-receipt.json", "artifact_matches": True}},
        "product": evaluate_product(cases, light, extra),
        "antes": [{"case": "oscuro-1440", "source_sha256": "abc", "copy_sha256": "abc"}],
    }


def self_test() -> int:
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB343 SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}")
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
           and all(r["verdict_by_pixels"] == "DIFERENCIA" for r in base["product"]["residual_cases"]))
    expect("synthetic-structural-clean", not structural_errors(base), str(structural_errors(base)[:2]))
    expect("dark-probe-accepted", topbar_dark_ok(_dark_probe()))
    expect("white-probe-rejected", not topbar_dark_ok(_dark_probe(bg=LIGHT_BG, paper=LIGHT_PAPER)))
    expect("light-probe-accepted", topbar_light_ok(_light_probe()))
    short_hex = _light_probe()
    short_hex["paperToken"] = "#fff"
    expect("light-short-hex-accepted", topbar_light_ok(short_hex))
    expect("dark-as-light-rejected", not topbar_light_ok(_dark_probe()))
    # White topbar in dark must fail the product.
    cases = [_synthetic_oscuro(w, RESIDUAL_EXPECTED_PP[w] + 0.1, 0.1) for w, _ in VIEWPORTS]
    cases[0] = _synthetic_oscuro(1440, RESIDUAL_EXPECTED_PP[1440] + 0.1, 0.1,
                                 probe=_dark_probe(bg=LIGHT_BG, paper=LIGHT_PAPER))
    expect("white-topbar-detected",
           evaluate_product(cases, base["visual"]["light_case"], base["extra_dark"])["verdict"] == "FAIL")
    # Strip still open must fail the product.
    cases2 = [_synthetic_oscuro(w, RESIDUAL_EXPECTED_PP[w] + 0.1, 0.1) for w, _ in VIEWPORTS]
    cases2[2] = _synthetic_oscuro(390, RESIDUAL_EXPECTED_PP[390] + 0.1, 5.0)
    expect("open-strip-detected",
           evaluate_product(cases2, base["visual"]["light_case"], base["extra_dark"])["verdict"] == "FAIL")
    # Repainted failing list + rehash must break structural recomputation.
    mutant = copy.deepcopy(base)
    mutant["product"]["strip_failing"] = ["oscuro-1440"]
    mutant["receipt_sha256"] = receipt_digest(mutant)
    expect("repainted-failing-list-detected", bool(structural_errors(mutant)))
    # Pixel re-derivation against synthetic PNGs: faithful passes, tampered fails.
    try:
        from PIL import Image as _PILImage
        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            sub = td_path / "referencia" / "pantallas"
            sub.mkdir(parents=True, exist_ok=True)
            _PILImage.new("RGB", (390, 844), (255, 255, 255)).save(sub / "oscuro-390.png")
            _img = _PILImage.new("RGB", (390, 844), (255, 255, 255))
            _img.putpixel((0, 0), (0, 0, 0))
            cand_png = td_path / "oscuro-390.png"
            _img.save(cand_png)
            region = 390 * 844
            true_pct = round(1 / region * 100.0, 3)
            strip_pct = round(1 / region * 100.0, 3)
            true_case = {"state": "oscuro", "width": 390, "height": 844,
                         "candidate": "oscuro-390.png", "region_box": [0, 0, 390, 844],
                         "pct_over_threshold": true_pct, "pixels_over": 1,
                         "region_pixels": region,
                         "strip_after": {"strip_pct_of_region": strip_pct, "sample_max_delta": 0}}
            faithful = {"visual": {"oscuro_cases": [dict(true_case)], "light_case": {}}}
            errs_f, checked_f = pixel_rederivation_errors(faithful, td_path, td_path)
            expect("pixel-rederive-faithful-pass", not errs_f and checked_f == 1, str(errs_f[:1]))
            tampered_case = dict(true_case)
            tampered_case["pct_over_threshold"] = round(true_pct + 1.0, 3)
            tampered = {"visual": {"oscuro_cases": [tampered_case], "light_case": {}}}
            errs_t, _ = pixel_rederivation_errors(tampered, td_path, td_path)
            expect("pixel-rederive-tampered-pct-detected", bool(errs_t))
    except Exception as exc:  # noqa: BLE001
        expect("pixel-rederive-faithful-pass", False, f"{type(exc).__name__}: {exc}")
    print(f"HDB343 SELFTEST overall: {'PASS' if not failures else 'FAIL ' + ','.join(failures)}")
    return 0 if not failures else 1


def verify_receipt_file(path: Path, kit_root: Path | None = None) -> int:
    kit_root = Path(kit_root) if kit_root else Path("/tmp/muse-r9-85Tbsb")
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB343 BLOCKED: kit not found at {kit_root} (pass --kit)")
        return 2
    receipt = json.loads(path.read_text(encoding="utf-8"))
    ok, _ = verify_receipt_object(receipt)
    errors = structural_errors(receipt)
    ev_dir = path.parent
    hash_bad: list[str] = []
    visual = receipt.get("visual") or {}
    candidates = list(visual.get("oscuro_cases") or [])
    if visual.get("light_case"):
        candidates.append(visual["light_case"])
    for case in candidates:
        png = ev_dir / str(case.get("candidate") or "")
        if case.get("candidate_sha256") and (not png.is_file()
                                             or sha256_file(png) != case["candidate_sha256"]):
            hash_bad.append(_case_key(case))
    extra = receipt.get("extra_dark") or {}
    if extra.get("candidate_sha256"):
        png = ev_dir / str(extra.get("candidate") or "")
        if not png.is_file() or sha256_file(png) != extra["candidate_sha256"]:
            hash_bad.append("tablero-oscuro-1440")
    for row in receipt.get("antes") or []:
        copy_png = ev_dir / str(row.get("copy") or "")
        if not copy_png.is_file() or sha256_file(copy_png) != row.get("copy_sha256"):
            hash_bad.append(str(row.get("case")))
    if hash_bad:
        errors = errors + [f"candidate hash mismatch: {hash_bad[:6]}"]
    pix_errors, rederived = pixel_rederivation_errors(receipt, ev_dir, kit_root)
    errors = errors + pix_errors
    if not ok:
        print("HDB343 VERIFY FAIL self-hash mismatch")
        return 1
    if errors:
        print(f"{MALFORMED_LABEL}: {errors[:4]}")
        return 1
    product = receipt.get("product") or {}
    print(f"HDB343 VERIFY PASS oscuro=3 rederived-pixels={rederived} "
          f"product={product.get('verdict')} light={(product.get('light') or {}).get('result')} "
          f"extra={(product.get('extra_dark_board') or {}).get('result')}")
    return 0


def default_binary() -> Path | None:
    return _default_binary_308()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=None)
    parser.add_argument("--kit", type=Path, default=Path("/tmp/muse-r9-85Tbsb"))
    parser.add_argument("--out", type=Path,
                        default=REPO_ROOT / "compat" / "evidence" / "hdb-343")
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
