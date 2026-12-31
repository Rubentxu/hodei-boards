#!/usr/bin/env python3
"""Visual parity re-measurement and triage harness (HDB-341).

HDB-335 compared the 138 R9-28 kit references on one Rust artifact
and computed FAIL (71 REQUIERE_REVISION / 67 DIFERENCIA). Six sheet
states showed a suspicious signature at desktop sizes (~18% at 1440,
~6.4% at 1280, near-identical across states) while passing at 390.
This harness re-captures every state in its CORRECT state, reusing
the owning tasks' navigation and seed discipline (the HDB-335 seed
pipeline: build_seed plus the declared alignments), on ONE current
build-once artifact, and classifies each of the 67 HDB-335
DIFERENCIA cases as:

- A: wrong-state capture in HDB-335 (the fresh correct-state capture
  meets the full region budget: pixels <= 1% over RGB 32 in the
  delivered region, inherited edges <= 4 px desktop / 6 px mobile,
  inherited flats within +/-5 RGB);
- B: real candidate defect, decomposed by bands/regions with counts;
- C: inherent (served data vs prototype demo data, or kit floor),
  with the floor measured kit-vs-kit re-rendered with the same
  rasterizer or cited from the owning task's persisted receipt.

Region budget (HDB-334/335 convention): content crop x=[234,W)
desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded). Sheet
states additionally report the owning tasks' sheet crop
x=[W-980,W) desktop so the visible-board strip can be isolated.
References are the kit oracle and are never regenerated from the
candidate. No FAIL is repainted as PASS without recomputing on the
fresh capture. HDB-335 evidence is read-only historical input.

Exit-code contract (no false successes):

- ``0`` -- harness integrity holds (kit verifies, seed/CLI agrees,
  every capture executed and recorded, classification complete).
  Product verdicts live in the receipt.
- ``1`` -- harness integrity failure (including malformed/repainted
  evidence in ``--verify``: structural assertions violated).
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
    VIEWPORTS,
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
from hdb309_receipt import WsServer, free_port  # noqa: E402,F401
from hdb322_receipt import _seed_library_folders  # noqa: E402
from hdb326_receipt import _seed_adr_body  # noqa: E402
from hdb333_receipt import _align_dependencies, _align_placeholders  # noqa: E402
from hdb334_receipt import (
    ROUTE_URL,
    _open_detalle_mouse,
    _seed_review_preview334,
    edge_tolerance,
    pixel_compare334,
    region_box,
)
from hdb335_receipt import (
    STATE_OWNER,
    STATES46,
    _prepare_state335,
    inherited_edge_flat335,
)

PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
# Declared rounding tolerance for --verify pixel re-derivation: recorded
# pcts are rounded to 3 decimals at capture, so re-derived values may
# differ by at most one unit in the last place (0.001 pp).
PIXEL_PCT_TOLERANCE_PP = 0.001
EXPECTED_CASES = 138
MALFORMED_LABEL = "MALFORMED-REPAINTED EVIDENCE"
# States whose owning tasks measure the sheet crop x=[W-980,W).
SHEET_STATES = {"detalle", "nueva", "conversacion", "ejecucion",
                "expediente", "relaciones", "responder"}
SHEET_W = 980
# Prior (HDB-335) evidence, read-only.
PRIOR_RECEIPT = REPO_ROOT / "compat" / "evidence" / "hdb-335" / "receipt.json"
CLASSIFICATION_FILE = (REPO_ROOT / "compat" / "evidence" / "hdb-341"
                       / "classification.json")
VALID_CLASSES = {"A", "B", "C"}


def _mem_available_gib() -> float:
    for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
        if line.startswith("MemAvailable:"):
            return int(line.split()[1]) / 1024 / 1024
    return 0.0


def _prior335_cases() -> dict[str, dict[str, Any]]:
    receipt = json.loads(PRIOR_RECEIPT.read_text(encoding="utf-8"))
    out: dict[str, dict[str, Any]] = {}
    for case in (receipt.get("visual") or {}).get("cases") or []:
        out[f"{case['state']}-{case['width']}"] = {
            "verdict": case.get("verdict"),
            "pct_over_threshold": case.get("pct_over_threshold"),
            "candidate_sha256": case.get("candidate_sha256"),
            "receipt_sha256": sha256_file(PRIOR_RECEIPT),
        }
    return out


def _iter_case_lists(node: Any):
    if isinstance(node, list) and node and all(isinstance(x, dict) for x in node):
        if "state" in node[0] and "width" in node[0]:
            yield node
    elif isinstance(node, dict):
        for value in node.values():
            yield from _iter_case_lists(value)
    elif isinstance(node, list):
        for value in node:
            yield from _iter_case_lists(value)


def owner_floor(state: str, width: int) -> dict[str, Any]:
    """Owner-persisted floor evidence (declared, read-only).

    Reads the owning task's receipt: ``same_rasterizer_kit_vs_local``
    (kit PNG vs locally re-rendered prototype, same Chromium, in the
    owner's region) and the owner's run1 candidate pct. Cited, never
    repainted; a missing value is reported as None.
    """
    owner = STATE_OWNER[state]
    alias = {"consola": "console"}.get(state, state)
    path = REPO_ROOT / "compat" / "evidence" / f"hdb-{owner}" / "receipt.json"
    base = {"owner_task": f"HDB-{owner}", "source": str(path.relative_to(REPO_ROOT)),
            "same_rasterizer_pct": None, "owner_candidate_pct": None,
            "owner_verdict": None, "found": False}
    if not path.is_file():
        return base
    try:
        receipt = json.loads(path.read_text(encoding="utf-8"))
    except Exception:
        return base
    visual = receipt.get("visual") or {}
    sr = visual.get("same_rasterizer_kit_vs_local") or {}
    entry = sr.get(f"{alias}-{width}") if isinstance(sr, dict) else None
    if isinstance(entry, dict):
        base["same_rasterizer_pct"] = entry.get("pct_over_threshold")
    for cases in _iter_case_lists(receipt.get("visual")):
        for case in cases:
            if case.get("state") == alias and int(case.get("width") or 0) == width:
                base.update({"owner_candidate_pct": case.get("pct_over_threshold"),
                             "owner_verdict": case.get("verdict"), "found": True})
                break
        if base["found"]:
            break
    return base


def band_decomposition(reference: Path, candidate: Path,
                       box: tuple[int, int, int, int],
                       sheet: bool, width: int) -> dict[str, Any]:
    """Pixel-difference counts by bands inside the delivered region."""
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

    if sheet and width > 390:
        sx = max(x0, width - SHEET_W)
        add(f"visible-board-strip x=[{x0},{sx})", diff[:, :sx - x0])
        add(f"sheet x=[{sx},{x1})", diff[:, sx - x0:])
    else:
        w = diff.shape[1]
        for i, (a, b) in enumerate([(0, w // 3), (w // 3, 2 * w // 3), (2 * w // 3, w)]):
            add(f"x-third-{i + 1}", diff[:, a:b])
    h = diff.shape[0]
    for i, (a, b) in enumerate([(0, h // 3), (h // 3, 2 * h // 3), (2 * h // 3, h)]):
        add(f"y-third-{i + 1}", diff[a:b, :])
    return {"bands": bands, "total_over": int(diff.sum())}


SCRIM_PROBE_JS = """() => {
  const layers = [];
  const stack = document.elementsFromPoint(Math.min(300, innerWidth - 50), 300);
  for (const el of stack) {
    const cs = getComputedStyle(el);
    const r = el.getBoundingClientRect();
    if (r.width > 0 && (cs.backgroundColor !== 'rgba(0, 0, 0, 0)'
        || el.tagName === 'DIALOG' || (el.className || '').includes('backdrop'))) {
      layers.push({tag: el.tagName, testid: el.getAttribute('data-testid'),
        cls: String(el.className || '').slice(0, 60), bg: cs.backgroundColor,
        opacity: cs.opacity, backdrop: cs.backdropFilter || null,
        rect: [Math.round(r.x), Math.round(r.y), Math.round(r.width), Math.round(r.height)]});
    }
  }
  const dialogs = Array.from(document.querySelectorAll('dialog')).map(d => ({
    open: d.open, id: d.id || null, cls: String(d.className || '').slice(0, 60)}));
  const fill = document.querySelector('.studio-task-backdrop-fill');
  const fillInfo = fill ? {bg: getComputedStyle(fill).backgroundColor,
    rect: (() => { const r = fill.getBoundingClientRect();
      return [Math.round(r.x), Math.round(r.y), Math.round(r.width), Math.round(r.height)]; })()}
    : null;
  const panel = document.querySelector('[data-testid="studio-task-panel"]');
  const rect = e => { if (!e) return null; const b = e.getBoundingClientRect();
    return [Math.round(b.x*100)/100, Math.round(b.y*100)/100, Math.round(b.width*100)/100, Math.round(b.height*100)/100]; };
  let banner = null;
  if (panel) {
    const el = Array.from(panel.querySelectorAll('*')).find(e => e.children.length === 0
      && /ND-101/.test(e.textContent || '') && !/SELECT|OPTION/.test(e.tagName));
    if (el) banner = {text: (el.textContent || '').trim().slice(0, 80), rect: rect(el),
      bg: getComputedStyle(el.closest('div') || el).backgroundColor};
  }
  const fieldsets = panel ? Array.from(panel.querySelectorAll('fieldset')).map(f => {
    const b = f.getBoundingClientRect();
    return {legend: (f.querySelector('legend')?.textContent || '').trim().slice(0, 40),
      y: Math.round(b.y*100)/100, h: Math.round(b.height*100)/100}; }) : [];
  const tb = document.querySelector('[data-testid="studio-topbar"]');
  return {layersAt300x300: layers.slice(0, 8), dialogs, backdropFill: fillInfo,
    panelRect: rect(panel), banner, fieldsets,
    topbarBg: tb ? getComputedStyle(tb).backgroundColor : null,
    bodyBg: getComputedStyle(document.body).backgroundColor,
    htmlTheme: document.documentElement.getAttribute('data-theme')}; }"""


PROTO_BANNER_JS = """() => {
  const rect = e => { if (!e) return null; const b = e.getBoundingClientRect();
    return [Math.round(b.x*100)/100, Math.round(b.y*100)/100, Math.round(b.width*100)/100, Math.round(b.height*100)/100]; };
  const panel = document.querySelector('#panel');
  const banner = panel ? Array.from(panel.querySelectorAll('#tiBody *')).find(
    e => e.children.length === 0 && /ND-101/.test(e.textContent || '')) : null;
  const fs = document.querySelectorAll('#tiBody fieldset');
  return {panelRect: rect(panel),
    banner: banner ? {text: (banner.textContent || '').trim().slice(0, 80), rect: rect(banner),
      bg: getComputedStyle(banner.closest('div') || banner).backgroundColor} : null,
    fieldsets: Array.from(fs).map(f => { const b = f.getBoundingClientRect();
      return {legend: (f.querySelector('legend')?.textContent || '').trim().slice(0, 40),
        y: Math.round(b.y*100)/100, h: Math.round(b.height*100)/100}; })}; }"""


def _proto_open_detalle(page: Any) -> None:
    page.locator(".taskcard .tasktitle").first.click(timeout=10000)
    page.wait_for_selector("#tiTitle", timeout=10000)
    page.wait_for_timeout(800)


PROTO_OPENERS = {
    "detalle": _proto_open_detalle,
    "ejecucion": lambda p: (_proto_open_detalle(p),
                           p.locator('#tiTabs button', has_text="Ejecución").first.click(timeout=10000),
                           p.wait_for_timeout(800)),
    "conversacion": lambda p: (_proto_open_detalle(p),
                               p.locator('#tiTabs button', has_text="Conversación").first.click(timeout=10000),
                               p.wait_for_selector("#tiBody textarea", timeout=10000),
                               p.wait_for_timeout(800)),
    "expediente": lambda p: (_proto_open_detalle(p),
                             p.locator('#tiTabs button', has_text="Expediente").first.click(timeout=10000),
                             p.wait_for_selector("#tiBody .box", timeout=10000),
                             p.wait_for_timeout(800)),
    "relaciones": lambda p: (_proto_open_detalle(p),
                             p.locator('#tiTabs button', has_text="Relaciones").first.click(timeout=10000),
                             p.wait_for_timeout(800)),
}


def _proto_open_responder(page: Any) -> None:
    page.evaluate("go('feedback', 1)")
    page.wait_for_selector("#workspace .box p", timeout=10000)
    page.wait_for_timeout(800)
    page.locator('#workspace .box button', has_text="Responder").first.click(timeout=10000)
    page.wait_for_selector("#tiTitle", timeout=10000)
    page.wait_for_selector("#tiBody textarea", timeout=10000)
    page.wait_for_timeout(800)


PROTO_OPENERS["responder"] = _proto_open_responder


def render_prototype_sheets(browser: Any, kit_root: Path,
                            out_dir: Path) -> dict[str, Any]:
    """Locally re-render the six sheet states (kit-vs-kit floor test).

    Same Chromium and locale as the candidate captures. Returns
    per-case pct of local-prototype vs kit reference in BOTH the
    delivered region and the sheet crop, so the visible-board strip
    floor is measured, not assumed.
    """
    from PIL import Image
    import numpy as np
    html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
    out_dir.mkdir(parents=True, exist_ok=True)
    results: dict[str, Any] = {}
    for width, height in VIEWPORTS:
        for state, opener in PROTO_OPENERS.items():
            page = browser.new_page(viewport={"width": width, "height": height},
                                    locale="en-US", timezone_id="Europe/Madrid",
                                    color_scheme="light")
            try:
                try:
                    page.clock.set_fixed_time(FIXED_TIME_UTC)
                except Exception:
                    pass
                page.goto(html.as_uri())
                page.wait_for_selector(".taskcard", timeout=30000)
                page.wait_for_timeout(800)
                opener(page)
                page.evaluate("document.fonts.ready")
                if state in ("detalle", "relaciones"):
                    results[f"proto-probe-{state}-{width}"] = page.evaluate(PROTO_BANNER_JS)
                shot = out_dir / f"{state}-{width}.png"
                page.screenshot(path=str(shot), animations="disabled")
                ref_file = reference_path(kit_root, state, width)
                r = pixel_compare334(ref_file, shot, region_box(state, width, height))
                sx = max(0, width - SHEET_W) if width > 390 else 0
                s = pixel_compare334(ref_file, shot, (sx, 0, width, height))
                results[f"{state}-{width}"] = {
                    "local_proto_vs_kit_region_pct": r.get("pct_over_threshold"),
                    "local_proto_vs_kit_sheet_pct": s.get("pct_over_threshold"),
                    "proto_file": shot.name,
                    "proto_sha256": sha256_file(shot)}
            except Exception as exc:  # noqa: BLE001
                results[f"{state}-{width}"] = {"error": f"{type(exc).__name__}: {str(exc)[:300]}"}
            finally:
                page.close()
    return results


def reference_path(kit_root: Path, state: str, width: int) -> Path:
    for sub in ("pantallas", "estados"):
        cand = kit_root / "referencia" / sub / f"{state}-{width}.png"
        if cand.is_file():
            return cand
    return kit_root / "referencia" / "pantallas" / f"{state}-{width}.png"


def capture_all341(browser: Any, server: WsServer, kit_root: Path,
                   out_dir: Path, r9_28_rows: list[dict[str, str]],
                   allocated: dict[str, Any],
                   prior: dict[str, dict[str, Any]]) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    """Capture and freshly measure every R9-28 reference (HDB-335 nav)."""
    cases: list[dict[str, Any]] = []
    probes: dict[str, Any] = {}
    by_size: dict[tuple[int, int], list[dict[str, str]]] = {}
    for row in r9_28_rows:
        by_size.setdefault((int(row["Ancho"]), int(row["Alto"])), []).append(row)
    for (width, height), rows in by_size.items():
        base_ctx = browser.new_context(
            viewport={"width": width, "height": height}, locale="en-US",
            timezone_id="Europe/Madrid", color_scheme="light")
        base_ctx.add_init_script(
            "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
            "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}")
        try:
            for row in rows:
                state = row["Estado"]
                ctx = base_ctx
                if state in ("oscuro", "compacto"):
                    c = browser.new_context(
                        viewport={"width": width, "height": height}, locale="en-US",
                        timezone_id="Europe/Madrid", color_scheme="light")
                    th = "dark" if state == "oscuro" else "light"
                    dn = "compact" if state == "compacto" else "comfortable"
                    c.add_init_script(
                        "try { localStorage.setItem('hodei.studioNavigation', 'on');"
                        " localStorage.setItem('hodei-local-actor', 'Ilargia');"
                        f" localStorage.setItem('backlog-theme', '{th}');"
                        f" localStorage.setItem('hodei.taskDensity', '{dn}'); }} catch (e) {{}}")
                    ctx = c
                page = ctx.new_page()
                reference = kit_root / row["Referencia"]
                box = region_box(state, width, height)
                inherited = inherited_edge_flat335(state, width)
                tol = edge_tolerance(width)
                edge_pass = (inherited["edge_max_delta"] is not None
                             and float(inherited["edge_max_delta"]) <= tol)
                flat_pass = (inherited["flat_max_delta"] is not None
                             and float(inherited["flat_max_delta"]) <= FLAT_TOLERANCE)
                key = f"{state}-{width}"
                case: dict[str, Any] = {
                    "state": state, "width": width, "height": height,
                    "owner_task": f"HDB-{STATE_OWNER[state]}",
                    "reference": row["Referencia"],
                    "reference_sha256_expected": row["SHA256"].strip().lower(),
                    "region_box": list(box),
                    "edge_max_delta_inherited": inherited["edge_max_delta"],
                    "edge_tolerance_px": tol, "edge_pass_inherited": edge_pass,
                    "flat_max_delta_inherited": inherited["flat_max_delta"],
                    "flat_pass_inherited": flat_pass,
                    "inherited_source": inherited["source"],
                    "inherited_owner_verdict": inherited.get("owner_verdict"),
                    "inherited_found": inherited["found"],
                    "prior335": prior.get(key),
                    "owner_floor": owner_floor(state, width),
                }
                try:
                    try:
                        page.clock.set_fixed_time(FIXED_TIME_UTC)
                    except Exception:
                        pass
                    _prepare_state335(page, server, state, allocated)
                    if (state in SHEET_STATES and width == 1440) or state in ("detalle", "relaciones", "oscuro"):
                        try:
                            probes[f"{state}-{width}"] = page.evaluate(SCRIM_PROBE_JS)
                        except Exception as exc:  # noqa: BLE001
                            probes[f"{state}-{width}"] = {"error": f"{type(exc).__name__}: {str(exc)[:200]}"}
                    page.evaluate("document.fonts.ready")
                    shot = out_dir / f"{state}-{width}.png"
                    page.screenshot(path=str(shot), animations="disabled")
                    pixels = pixel_compare334(reference, shot, box)
                    sheet_pct = None
                    if state in SHEET_STATES and width > 390:
                        sx = width - SHEET_W
                        sheet_pct = pixel_compare334(reference, shot, (sx, 0, width, height)).get("pct_over_threshold")
                    bands = band_decomposition(reference, shot, box,
                                               state in SHEET_STATES, width)
                    inherited_complete = bool(inherited["found"] and edge_pass and flat_pass)
                    verdict = ("REQUIERE_REVISION"
                               if pixels.get("verdict") == "REQUIERE_REVISION" and inherited_complete
                               else "DIFERENCIA")
                    case.update({
                        "verdict": verdict, "pixel_verdict": pixels.get("verdict"),
                        "pct_over_threshold": pixels.get("pct_over_threshold"),
                        "sheet_crop_pct": sheet_pct,
                        "pixels_over": pixels.get("pixels_over"),
                        "region_pixels": pixels.get("region_pixels"),
                        "outlier_bbox": pixels.get("outlier_bbox"),
                        "bands": bands,
                        "candidate": shot.name,
                        "candidate_sha256": sha256_file(shot),
                    })
                except Exception as exc:  # noqa: BLE001
                    case.update({
                        "verdict": "NOT_RUN", "pixel_verdict": "NOT_RUN",
                        "capture_error": f"{type(exc).__name__}: {str(exc)[:300]}",
                    })
                cases.append(case)
                page.close()
                if ctx is not base_ctx:
                    ctx.close()
        finally:
            base_ctx.close()
    return cases, probes


def _load_classification() -> tuple[dict[str, Any], str | None]:
    if not CLASSIFICATION_FILE.is_file():
        return {}, None
    raw = CLASSIFICATION_FILE.read_bytes()
    return json.loads(raw.decode("utf-8")), hashlib.sha256(raw).hexdigest()


def budget_pass(case: dict[str, Any]) -> bool:
    return case.get("verdict") == "REQUIERE_REVISION"


def failing_cases(cases: list[dict[str, Any]]) -> list[str]:
    return [f"{c.get('state')}-{c.get('width')}" for c in cases if not budget_pass(c)]


def classify_cases(cases: list[dict[str, Any]],
                   classification: dict[str, Any]) -> dict[str, Any]:
    """Assign A/B/C per triage case (authored file + rule fallback).

    Triage set = cases DIFERENCIA in HDB-335 (67) union fresh
    DIFERENCIA. Class A additionally requires the fresh full budget
    to pass (recomputed pixels + inherited edges/flats); the runner
    refuses a declared A whose fresh budget fails.
    """
    authored = (classification or {}).get("cases") or {}
    out: dict[str, Any] = {}
    for case in cases:
        key = f"{case['state']}-{case['width']}"
        prior = case.get("prior335") or {}
        in_triage = prior.get("verdict") == "DIFERENCIA" or case.get("verdict") == "DIFERENCIA"
        if not in_triage:
            out[key] = {"clase": "-", "nota": "budget passes fresh and passed in HDB-335"}
            continue
        entry = authored.get(key)
        if entry:
            out[key] = dict(entry)
        elif budget_pass(case) and prior.get("verdict") == "DIFERENCIA":
            out[key] = {"clase": "A", "subclase": "regla-presupuesto",
                        "decisivo": "fresh correct-state capture meets the full budget"}
        else:
            out[key] = {"clase": "PENDIENTE", "subclase": "sin-clasificar"}
    return out


def structural_errors(receipt: dict[str, Any]) -> list[str]:
    errors: list[str] = []
    visual = receipt.get("visual") or {}
    cases = visual.get("cases") or []
    if visual.get("expected_cases") != EXPECTED_CASES or len(cases) != EXPECTED_CASES:
        errors.append(f"visual inventory violated: expected_cases==138 required, "
                      f"got {visual.get('expected_cases')!r} cases={len(cases)}")
    recorded = visual.get("failing_cases")
    recomputed = failing_cases(cases)
    if recorded != recomputed:
        errors.append(f"visual.failing_cases violated: recorded != recomputed "
                      f"({len(recorded) if isinstance(recorded, list) else 'nonlist'} vs {len(recomputed)})")
    triage = receipt.get("triage") or {}
    entries = triage.get("entries") or {}
    summary = triage.get("summary") or {}
    if not isinstance(entries, dict) or not entries:
        errors.append("triage.entries violated: classification entries required")
        entries = {}
    pending = [k for k, v in entries.items() if isinstance(v, dict) and v.get("clase") == "PENDIENTE"]
    if pending:
        errors.append(f"triage.entries violated: PENDIENTE remains for {pending[:6]}")
    bad = [k for k, v in entries.items() if isinstance(v, dict)
           and v.get("clase") not in VALID_CLASSES and v.get("clase") != "-"]
    if bad:
        errors.append(f"triage.entries violated: invalid clase for {bad[:6]}")
    counts = {"A": 0, "B": 0, "C": 0}
    for v in entries.values():
        if isinstance(v, dict) and v.get("clase") in counts:
            counts[v["clase"]] += 1
    if summary.get("A") != counts["A"] or summary.get("B") != counts["B"] or summary.get("C") != counts["C"]:
        errors.append(f"triage.summary violated: recorded {summary} != recomputed {counts}")
    # A declared case must recompute as a fresh budget pass.
    by_key = {f"{c.get('state')}-{c.get('width')}": c for c in cases}
    for key, entry in entries.items():
        if isinstance(entry, dict) and entry.get("clase") == "A":
            case = by_key.get(key)
            if case is None or not budget_pass(case):
                errors.append(f"triage A-case {key} violated: fresh budget does not pass")
    if receipt.get("binario", {}).get("build_once_receipt") in (None, "NOT_FOUND"):
        errors.append("binario.build_once_receipt violated: persisted build-once required")
    return errors


def evaluate(receipt: dict[str, Any]) -> dict[str, Any]:
    malformed = structural_errors(receipt)
    cases = (receipt.get("visual") or {}).get("cases") or []
    failing = failing_cases(cases)
    verdict = "PASS" if not failing and not malformed else "FAIL"
    return {"verdict": verdict, "failing": failing, "structural_errors": malformed}


def _repo_status_excluding_evidence() -> str:
    proc = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "status", "--porcelain"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False)
    raw = proc.stdout if proc.returncode == 0 else ""
    lines = [line for line in raw.splitlines() if "compat/evidence/hdb-341" not in line
             and "compat/runner/hdb341" not in line]
    return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary or default_binary()
    kit_root: Path = args.kit
    if not binary or not Path(binary).is_file():
        print("HDB341 BLOCKED: release binary not found (build it or pass --binary)")
        return 2
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB341 BLOCKED: kit not found at {kit_root} (pass --kit)")
        return 2
    if _mem_available_gib() < 20.0:
        print(f"HDB341 BLOCKED: MemAvailable {_mem_available_gib():.1f} GiB < 20 GiB")
        return 2
    try:
        from playwright.sync_api import sync_playwright  # noqa: F401
    except Exception as exc:  # noqa: BLE001
        print(f"HDB341 BLOCKED: playwright unavailable: {exc}")
        return 2
    integrity_failures: list[str] = []
    out_dir: Path = args.out
    out_dir.mkdir(parents=True, exist_ok=True)
    proto_dir = out_dir / "proto-local"
    if args.workdir:
        work_root = Path(args.workdir)
        work_root.mkdir(parents=True, exist_ok=True)
    else:
        base = Path("/var/mnt/DiscoAgentic/hdb341-run-work")
        base.mkdir(parents=True, exist_ok=True)
        work_root = Path(tempfile.mkdtemp(prefix="hdb341-", dir=str(base)))
    prior = _prior335_cases()
    classification, classification_sha = _load_classification()
    receipt: dict[str, Any] = {
        "tarea": "HDB-341",
        "alcance": ("Paridad visual R9: remedida en estado correcto de las 138 "
                    "referencias y triaje de las 67 DIFERENCIA de HDB-335 en "
                    "A (captura en estado erroneo en 335) / B (defecto real "
                    "del candidato) / C (inherente: dato servido frente a demo "
                    "o suelo del kit), sobre UN artefacto build-once actual, "
                    "sin regenerar ninguna referencia desde el candidato y "
                    "sin reescribir la evidencia historica de HDB-335"),
        "metodo": {
            "references": "kit matrices/Visual.csv R9-28 (138 rows) verified by SHA; oracle never regenerated from the candidate",
            "pixels": f"fresh re-measurement: delivered-region pixels with max RGB > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
            "regions": "x=[234,W) desktop / x=[0,W) mobile, y=[0,H); sheet states also report sheet crop x=[W-980,W)",
            "edges_flats": "inherited declared per case from owning receipt (335 discipline), 4px/6px and +/-5 RGB",
            "navigation_seed": "HDB-335 pipeline verbatim: build_seed + placeholders/dependencies/library/ADR alignments + per-copy review preview; owner openers via _prepare_state335",
            "bands": "per-case band decomposition (strip/sheet for sheet states, thirds otherwise) with pixel counts",
            "scrim_probe": "DOM probe at (300,300) in sheet states at 1440: layer stack, dialogs, backdrop fill computed style",
            "kit_floor": "six sheet states re-rendered locally from the kit prototype HTML in the same Chromium (proto-local/); other floors cited from owner receipts (same_rasterizer_kit_vs_local), never re-measured silently",
            "classification": "classification.json authored after visual inspection of bands/crops; embedded with its sha256; class A requires fresh full-budget pass recomputed in this capture",
            "prior335": "HDB-335 receipt read-only; fresh verdicts never repaint prior ones",
        },
    }
    server: WsServer | None = None
    try:
        visual_rows, manifest = load_visual(kit_root)
        kit_check = verify_references(kit_root, manifest)
        r9_28 = [r for r in visual_rows if r.get("Caso") == "R9-28"]
        if kit_check["missing"] or kit_check["altered"] or kit_check["checked"] != len(manifest):
            integrity_failures.append("reference verification failed")
        if len(r9_28) != 138 or sorted(set(r["Estado"] for r in r9_28)) != STATES46:
            integrity_failures.append("R9-28 inventory drift")
        receipt["kit"] = {
            "unique_references": len(manifest), "r9_28_rows": len(r9_28),
            "checked": kit_check["checked"], "missing": kit_check["missing"],
            "altered": kit_check["altered"],
            "reference_manifest_sha256": None,
        }
        receipt["binario"] = binary_fingerprint(Path(binary))
        bo_env = os.environ.get("HDB341_BUILD_ONCE", "")
        bo_path = Path(bo_env) if bo_env else (out_dir / "build-once-receipt.json")
        if bo_path.is_file():
            bo_doc = json.loads(bo_path.read_text(encoding="utf-8"))
            bo_artifact = (bo_doc.get("artifact") or {}).get("sha256")
            receipt["binario"]["build_once_receipt"] = {
                "file": bo_path.name, "sha256": sha256_file(bo_path),
                "source_sha": bo_doc.get("source_sha"), "artifact_sha256": bo_artifact,
                "artifact_matches": bo_artifact == receipt["binario"].get("sha256"),
            }
            if not receipt["binario"]["build_once_receipt"]["artifact_matches"]:
                integrity_failures.append("build-once artifact mismatch")
        else:
            receipt["binario"]["build_once_receipt"] = "NOT_FOUND"
            integrity_failures.append("build-once receipt not found in evidence dir")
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
        hod_master = master / id_map["projects"]["HOD"]["dir"]
        seed_cli = compare_cli_to_seed(id_map["tasks"], Path(binary), master, seed_data)
        align_conditions: dict[str, Any] = {}
        align_conditions["placeholders"] = _align_placeholders(hod_master)
        align_conditions["dependencies"] = _align_dependencies(master, id_map, seed_data)
        align_conditions["library_folders"] = _seed_library_folders(Path(binary), master, id_map)
        align_conditions["adr_body"] = _seed_adr_body(Path(binary), master, id_map)
        receipt["seed"] = {
            "projects": id_map["projects"], "board_counts_hod": id_map["board_counts_hod"],
            "board_counts_ok": counts_ok,
            "allocated": {r["seed_key"]: r.get("allocated_id") for r in id_map["tasks"]},
            "conditions": align_conditions,
        }
        allocated = receipt["seed"]["allocated"]
        run_dir = work_root / "run-seed"
        if run_dir.exists():
            shutil.rmtree(run_dir)
        shutil.copytree(master, run_dir)
        preview_run = _seed_review_preview334(Path(binary), run_dir / id_map["projects"]["HOD"]["dir"], str(allocated["HOD-101"]))
        align_conditions["review_preview"] = "minted per run copy (HDB-334 discipline)"
        align_conditions["review_preview_token_run"] = preview_run.get("token")
        receipt["seed_cli"] = seed_cli
        if seed_cli.get("mismatches"):
            integrity_failures.append(f"seed CLI agreement failed: {str(seed_cli)[:300]}")
        from playwright.sync_api import sync_playwright
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(args=["--disable-gpu", "--disable-lcd-text"])
            receipt["browser_version"] = browser.version
            server = WsServer(Path(binary), run_dir, work_root / "run-server.log", "/api/workspace")
            if not server.ready():
                integrity_failures.append("capture server did not become ready")
                raise RuntimeError("capture server not ready")
            cases, probes = capture_all341(browser, server, kit_root, out_dir, r9_28, allocated, prior)
            server.stop()
            server = None
            proto_floor = render_prototype_sheets(browser, kit_root, proto_dir)
            browser.close()
        receipt["scrim_probes_1440"] = probes
        receipt["kit_floor_local_proto"] = proto_floor
        # Fresh edge/flat recomputation for detalle from the DOM probes
        # (candidate banner/panel rects vs locally rendered prototype).
        # The inherited HDB-314 values came from an unaligned seed
        # without the dependency banner; the aligned state restores it.
        for case in cases:
            if case["state"] != "detalle":
                continue
            cand = (probes.get(f"detalle-{case['width']}") or {})
            proto = (proto_floor.get(f"proto-probe-detalle-{case['width']}") or {})
            cb, pb = cand.get("banner") or {}, proto.get("banner") or {}
            if cb.get("rect") and pb.get("rect"):
                edge = max(abs(a - b) for a, b in zip(cb["rect"], pb["rect"]))
                flat = None
                if cb.get("bg") and pb.get("bg"):
                    def _rgb(s: str) -> list[int]:
                        return [int(x) for x in s.replace("rgba(", "").replace("rgb(", "").rstrip(")").split(",")[:3]]
                    flat = max(abs(a - b) for a, b in zip(_rgb(cb["bg"]), _rgb(pb["bg"])))
                case["edge_max_delta_fresh_probe"] = round(float(edge), 2)
                case["flat_max_delta_fresh_probe"] = flat
                case["edge_flat_source"] = "fresh-probe-vs-local-proto"
                tol = case["edge_tolerance_px"]
                fresh_ok = (float(edge) <= tol and flat is not None and flat <= FLAT_TOLERANCE)
                case["edge_pass_fresh_probe"] = bool(float(edge) <= tol)
                case["flat_pass_fresh_probe"] = bool(flat is not None and flat <= FLAT_TOLERANCE)
                if fresh_ok and case.get("pixel_verdict") == "REQUIERE_REVISION":
                    case["verdict"] = "REQUIERE_REVISION"
                case["banner_text_candidate"] = cb.get("text")
                case["banner_text_prototype"] = pb.get("text")
        entries = classify_cases(cases, classification)
        summary_triage = {"A": 0, "B": 0, "C": 0, "-": 0, "PENDIENTE": 0}
        for v in entries.values():
            summary_triage[v.get("clase")] = summary_triage.get(v.get("clase"), 0) + 1
        prior_failing = sorted(k for k, v in prior.items() if v.get("verdict") == "DIFERENCIA")
        receipt["triage"] = {
            "classification_file": "classification.json",
            "classification_sha256": classification_sha,
            "prior335_failing": prior_failing,
            "prior335_failing_count": len(prior_failing),
            "entries": entries, "summary": {"A": summary_triage["A"], "B": summary_triage["B"], "C": summary_triage["C"]},
            "summary_full": summary_triage,
        }
        correcciones: list[dict[str, Any]] = []
        for key in sorted(entries):
            e = entries[key]
            if e.get("clase") == "B":
                case = next(c for c in cases if f"{c['state']}-{c['width']}" == key)
                correcciones.append({"case": key, "estado": case["state"], "width": case["width"],
                                     "propietaria": case["owner_task"],
                                     "subclase": e.get("subclase"), "correccion": e.get("correccion"),
                                     "decisivo": e.get("decisivo")})
        receipt["correcciones"] = correcciones
        summary: dict[str, Any] = {}
        for c in cases:
            summary[c["verdict"]] = summary.get(c["verdict"], 0) + 1
        receipt["visual"] = {
            "expected_cases": 138, "cases": cases, "summary": summary,
            "failing_cases": failing_cases(cases),
        }
        evaluated = evaluate(receipt)
        receipt["verdict"] = evaluated["verdict"]
        receipt["verdict_detail"] = (f"fresh verdicts on the current build-once artifact; "
                                     f"{len(evaluated['failing'])} region budgets fail; "
                                     f"triage A={summary_triage['A']} B={summary_triage['B']} C={summary_triage['C']}")
        receipt["harness_integrity"] = {
            "ok": not integrity_failures and not evaluated["structural_errors"],
            "failures": integrity_failures + evaluated["structural_errors"],
            "repo_status_before_excluding_evidence": _repo_status_excluding_evidence(),
            "mem_available_gib_at_start": round(_mem_available_gib(), 1),
            "rustc_wrapper": "empty (declared, infra note only)",
        }
        receipt["receipt_sha256"] = receipt_digest(receipt)
        out_path = out_dir / "receipt.json"
        out_path.write_text(json.dumps(receipt, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"HDB341 verdict={receipt['verdict']} cases={len(cases)} summary={summary}")
        print(f"HDB341 triage A={summary_triage['A']} B={summary_triage['B']} C={summary_triage['C']} pendiente={summary_triage['PENDIENTE']}")
        print(f"HDB341 receipt={out_path} sha256={receipt['receipt_sha256']}")
        return 0 if receipt["harness_integrity"]["ok"] else 1
    finally:
        if server is not None:
            try:
                server.stop()
            except Exception:
                pass


def _synthetic_receipt() -> dict[str, Any]:
    cases = []
    for state in STATES46:
        for width in (1440, 1280, 390):
            cases.append({"state": state, "width": width,
                          "verdict": "REQUIERE_REVISION", "pct_over_threshold": 0.5})
    entries = {f"{c['state']}-{c['width']}": {"clase": "-", "nota": "synthetic"} for c in cases}
    entries["detalle-1440"] = {"clase": "B", "subclase": "velo", "decisivo": "synthetic"}
    entries["detalle-1280"] = {"clase": "C", "subclase": "suelo", "decisivo": "synthetic"}
    return {
        "visual": {"expected_cases": EXPECTED_CASES, "cases": cases,
                   "failing_cases": failing_cases(cases)},
        "triage": {"entries": entries, "summary": {"A": 0, "B": 1, "C": 1}},
        "binario": {"build_once_receipt": {"file": "build-once-receipt.json"}},
    }


def self_test() -> int:
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB341 SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}")
        if not ok:
            failures.append(name)

    import copy
    base = _synthetic_receipt()
    base["receipt_sha256"] = receipt_digest(base)
    ok, _ = verify_receipt_object(base)
    expect("receipt-self-hash", ok)
    forged = forge_receipt(base)
    okf, _ = verify_receipt_object(forged)
    expect("forged-receipt-detected", not okf)
    expect("evaluate-pass-base", evaluate(base)["verdict"] == "PASS")
    # Repainting a B as C with rehash must break the summary assertion.
    mutant = copy.deepcopy(base)
    mutant["triage"]["entries"]["detalle-1440"] = {"clase": "C", "decisivo": "repainted"}
    mutant["receipt_sha256"] = receipt_digest(mutant)
    expect("repainted-class-detected", bool(structural_errors(mutant)))
    # Declaring A on a failing fresh budget must be refused.
    mutant = copy.deepcopy(base)
    mutant["visual"]["cases"][0]["verdict"] = "DIFERENCIA"
    mutant["visual"]["failing_cases"] = failing_cases(mutant["visual"]["cases"])
    k0 = f"{mutant['visual']['cases'][0]['state']}-{mutant['visual']['cases'][0]['width']}"
    mutant["triage"]["entries"][k0] = {"clase": "A", "decisivo": "wishful"}
    mutant["triage"]["summary"] = {"A": 1, "B": 1, "C": 1}
    mutant["receipt_sha256"] = receipt_digest(mutant)
    expect("false-A-detected", bool(structural_errors(mutant)))
    # Deleting the classification must be caught.
    mutant = copy.deepcopy(base)
    mutant["triage"]["entries"] = {}
    mutant["receipt_sha256"] = receipt_digest(mutant)
    expect("deleted-classification-detected", bool(structural_errors(mutant)))
    # Tampered failing list + rehash must be caught.
    mutant = copy.deepcopy(base)
    mutant["visual"]["failing_cases"] = ["detalle-1440"]
    mutant["receipt_sha256"] = receipt_digest(mutant)
    expect("tampered-failing-list-detected", bool(structural_errors(mutant)))
    # Manipulated pct in a temp copy must be caught by pixel re-derivation
    # against synthetic persisted PNGs (faithful pct must pass).
    try:
        from PIL import Image as _PILImage
        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            ref_png, cand_png = td_path / "ref.png", td_path / "cand.png"
            _PILImage.new("RGB", (20, 10), (255, 255, 255)).save(ref_png)
            _img = _PILImage.new("RGB", (20, 10), (255, 255, 255))
            _img.putpixel((0, 0), (0, 0, 0))
            _img.save(cand_png)
            true_case = {"state": "detalle", "width": 1440, "verdict": "DIFERENCIA",
                         "reference": str(ref_png), "candidate": "cand.png",
                         "region_box": [0, 0, 20, 10], "pct_over_threshold": 0.5,
                         "pixels_over": 1, "region_pixels": 200}
            faithful = {"visual": {"cases": [dict(true_case)]}}
            errs_f, _checked_f = pixel_rederivation_errors(faithful, td_path, td_path)
            expect("pixel-rederive-faithful-pass", not errs_f, str(errs_f[:1]))
            tampered_case = dict(true_case)
            tampered_case["pct_over_threshold"] = 1.5
            tampered = {"visual": {"cases": [tampered_case]}}
            errs_t, _checked_t = pixel_rederivation_errors(tampered, td_path, td_path)
            expect("pixel-rederive-tampered-pct-detected", bool(errs_t))
    except Exception as exc:  # noqa: BLE001
        expect("pixel-rederive-tampered-pct-detected", False, f"{type(exc).__name__}: {exc}")
    print(f"HDB341 SELFTEST overall: {'PASS' if not failures else 'FAIL ' + ','.join(failures)}")
    return 0 if not failures else 1


def _reference_for(case: dict[str, Any], ev_dir: Path, kit_root: Path) -> Path | None:
    ref = str(case.get("reference") or "")
    candidates: list[Path] = []
    if ref:
        raw = Path(ref)
        if raw.is_absolute():
            candidates.append(raw)
        else:
            candidates += [kit_root / raw, ev_dir / raw]
    state, width = case.get("state"), case.get("width")
    if isinstance(state, str) and isinstance(width, int):
        candidates.append(reference_path(kit_root, state, width))
    for cand in candidates:
        if cand.is_file():
            return cand
    return candidates[0] if candidates else None


def pixel_rederivation_errors(
        receipt: dict[str, Any], ev_dir: Path,
        kit_root: Path) -> tuple[list[str], int]:
    """Re-derive each recorded pixel pct from persisted PNGs vs the kit.

    Fails (per case) when a persisted capture or its kit reference is
    missing, when the re-derived pct (>32 RGB) differs from the recorded
    ``pct_over_threshold`` by more than the declared rounding tolerance
    (``PIXEL_PCT_TOLERANCE_PP``), when exact ``pixels_over``/
    ``region_pixels`` disagree, or when a ``REQUIERE_REVISION`` verdict
    is paired with a re-derived pct over budget (necessary condition of
    the capture rule, checked without trusting the recorded verdict).
    Inherited edges/flats are NOT re-derived here (declared future
    hardening; see README); the detalle fresh-probe deltas are checked
    arithmetically by ``_probe_rederivation_errors``.
    """
    errors: list[str] = []
    checked = 0
    cases = (receipt.get("visual") or {}).get("cases") or []
    for case in cases:
        recorded = case.get("pct_over_threshold")
        if recorded is None:
            continue
        key = f"{case.get('state')}-{case.get('width')}"
        if not isinstance(recorded, (int, float)):
            errors.append(f"pixel re-derivation {key}: recorded pct not numeric: {recorded!r}")
            continue
        cand = ev_dir / str(case.get("candidate") or "")
        ref = _reference_for(case, ev_dir, kit_root)
        box = case.get("region_box")
        if (not cand.is_file() or ref is None or not ref.is_file()
                or not (isinstance(box, (list, tuple)) and len(box) == 4)):
            errors.append(f"pixel re-derivation unavailable {key}: persisted candidate, kit reference or region_box missing")
            continue
        res = pixel_compare334(ref, cand, tuple(int(v) for v in box))
        recomputed = res.get("pct_over_threshold")
        if recomputed is None:
            errors.append(f"pixel re-derivation failed {key}: {res.get('error', 'pct missing')}")
            continue
        checked += 1
        if abs(float(recomputed) - float(recorded)) > PIXEL_PCT_TOLERANCE_PP + 1e-9:
            errors.append(f"pixel pct mismatch {key}: recorded {recorded} vs re-derived {recomputed} (tol +/-{PIXEL_PCT_TOLERANCE_PP} pp)")
        if case.get("pixels_over") is not None and res.get("pixels_over") != case["pixels_over"]:
            errors.append(f"pixels_over mismatch {key}: recorded {case['pixels_over']} vs re-derived {res.get('pixels_over')}")
        if case.get("region_pixels") is not None and res.get("region_pixels") != case["region_pixels"]:
            errors.append(f"region_pixels mismatch {key}: recorded {case['region_pixels']} vs re-derived {res.get('region_pixels')}")
        if case.get("verdict") == "REQUIERE_REVISION" and float(recomputed) > MAX_PCT_OVER:
            errors.append(f"verdict/pixel mismatch {key}: REQUIERE_REVISION with re-derived pct {recomputed} > {MAX_PCT_OVER}%")
    return errors, checked


def _probe_rederivation_errors(receipt: dict[str, Any]) -> list[str]:
    """Re-derive detalle fresh-probe edge/flat deltas from persisted probes.

    Arithmetic only over probe values already persisted in the receipt
    (candidate banner vs locally rendered prototype banner); a recorded
    delta that disagrees with its own probes is tampered evidence. Full
    DOM re-execution in --verify remains future hardening.
    """
    errors: list[str] = []
    probes = receipt.get("scrim_probes_1440") or {}
    proto = receipt.get("kit_floor_local_proto") or {}
    cases = (receipt.get("visual") or {}).get("cases") or []

    def _rgb3(s: str) -> list[int]:
        return [int(x) for x in s.replace("rgba(", "").replace("rgb(", "").rstrip(")").split(",")[:3]]

    for case in cases:
        if case.get("edge_flat_source") != "fresh-probe-vs-local-proto":
            continue
        key = f"{case.get('state')}-{case.get('width')}"
        width = case.get("width")
        cand = (probes.get(f"detalle-{width}") or {}).get("banner") or {}
        prot = (proto.get(f"proto-probe-detalle-{width}") or {}).get("banner") or {}
        if not cand.get("rect") or not prot.get("rect"):
            errors.append(f"fresh-probe re-derivation unavailable {key}: persisted banner probe missing")
            continue
        try:
            edge = max(abs(a - b) for a, b in zip(cand["rect"], prot["rect"]))
            flat = max(abs(a - b) for a, b in zip(_rgb3(cand["bg"]), _rgb3(prot["bg"]))) if cand.get("bg") and prot.get("bg") else None
        except Exception as exc:  # noqa: BLE001
            errors.append(f"fresh-probe re-derivation failed {key}: {type(exc).__name__}: {exc}")
            continue
        recorded_edge = case.get("edge_max_delta_fresh_probe")
        if recorded_edge is None or abs(float(edge) - float(recorded_edge)) > 0.011:
            errors.append(f"fresh edge mismatch {key}: recorded {recorded_edge} vs re-derived {round(float(edge), 2)}")
        recorded_flat = case.get("flat_max_delta_fresh_probe")
        if flat is not None and recorded_flat is not None and flat != recorded_flat:
            errors.append(f"fresh flat mismatch {key}: recorded {recorded_flat} vs re-derived {flat}")
    return errors


def verify_receipt_file(path: Path, kit_root: Path | None = None) -> int:
    kit_root = Path(kit_root) if kit_root else Path("/tmp/muse-r9-85Tbsb")
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB341 BLOCKED: kit not found at {kit_root} (pass --kit)")
        return 2
    receipt = json.loads(path.read_text(encoding="utf-8"))
    ok, _ = verify_receipt_object(receipt)
    errors = structural_errors(receipt)
    ev = evaluate(receipt)
    # Persisted candidate hashes must match the receipt.
    ev_dir = path.parent
    hash_bad: list[str] = []
    for case in (receipt.get("visual") or {}).get("cases") or []:
        png = ev_dir / str(case.get("candidate") or "")
        if case.get("candidate_sha256") and (not png.is_file()
                                             or sha256_file(png) != case["candidate_sha256"]):
            hash_bad.append(f"{case.get('state')}-{case.get('width')}")
    if hash_bad:
        errors = errors + [f"candidate hash mismatch: {hash_bad[:6]}"]
    # Re-derive pixels from persisted captures vs the kit; do not trust
    # the recorded pct/verdict fields alone. Fresh-probe deltas are
    # re-derived arithmetically from the persisted probes.
    pix_errors, rederived = pixel_rederivation_errors(receipt, ev_dir, kit_root)
    errors = errors + pix_errors + _probe_rederivation_errors(receipt)
    # Classification file hash must match the embedded one (when present).
    triage = receipt.get("triage") or {}
    embedded = triage.get("classification_sha256")
    if embedded:
        if not CLASSIFICATION_FILE.is_file():
            errors.append("classification file missing beside receipt")
        elif sha256_file(CLASSIFICATION_FILE) != embedded:
            errors.append("classification sha mismatch vs embedded")
    if not ok:
        print(f"HDB341 VERIFY FAIL self-hash mismatch")
        return 1
    if errors:
        print(f"{MALFORMED_LABEL}: {errors[:4]}")
        return 1
    print(f"HDB341 VERIFY PASS cases=138 rederived-pixels={rederived} failing={len(ev['failing'])} verdict={ev['verdict']}")
    return 0


def default_binary() -> Path | None:
    return _default_binary_308()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=None)
    parser.add_argument("--kit", type=Path, default=Path("/tmp/muse-r9-85Tbsb"))
    parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-341")
    parser.add_argument("--workdir", type=Path, default=None)
    parser.add_argument("--verify", type=Path, default=None)
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        return self_test()
    if args.verify:
        return verify_receipt_file(args.verify, args.kit)
    return full_run(args)


if __name__ == "__main__":
    raise SystemExit(main())
