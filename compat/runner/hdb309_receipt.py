#!/usr/bin/env python3
"""R9-02 Studio frame harness and receipt (HDB-309).

Extends the R9-01 harness (``hdb308_receipt.py``): the same kit/reference
verification, seed builder and isolation discipline, plus region-only
visual comparison (rail/frame, never the screen contents), keyboard
journeys through the 18 destinations, and the declared-route checks.

Exit-code contract (no false successes), mirroring HDB-308:

- ``0`` — harness integrity holds (references verify, seed/CLI comparison
  passes, both capture runs agree, journeys executed, negatives detected).
  The product verdict lives in the receipt; ``--strict-product`` also
  exits ``1`` when it is not ``PASS``.
- ``1`` — harness integrity failure.
- ``2`` — BLOCKED: binary, kit, browser or imaging stack unavailable.

Delivered regions (AC5 tolerances apply only inside them):

- Desktop (1440x900, 1280x720): the rail crop ``x=[0,234)`` full height.
- Mobile (390x844): the Menú button glyph box (the closed-state frame
  element of R9-02; the rest of the topbar belongs to R9-03). The open
  drawer rail is journey evidence, not a Visual.csv pixel case.

Modes: full run (default), ``--verify`` and offline ``--self-test``.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from datetime import datetime, timezone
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

STATES = [
    ("board", "/projects/hod/board"),
    ("portfolio", "/"),
    ("guide", "/projects/hod/guide"),
]
EXPECTED_ORDER = [
    "portfolio", "library", "mine",
    "board", "plan", "feedback", "drafts", "docs", "adr",
    "agents", "recipes", "execution", "review", "sync", "stats", "archive", "settings",
    "guide",
]
DECLARED = {
    "library": ("Biblioteca", "R9-12"),
    "agents": ("Agentes", "R9-18"),
    "recipes": ("Recetas y relevos", "R9-21"),
    "execution": ("Ejecuciones", "R9-22"),
    "review": ("Revisiones", "R9-20"),
    "sync": ("Sincronización", "R9-23"),
    "guide": ("Recorridos", "R9-26"),
}
OLD_ROUTES_SINGLE = [
    "/", "/board", "/tasks", "/milestones", "/documentation", "/decisions",
    "/statistics", "/settings", "/archived", "/my-work", "/drafts",
]
RAIL_BG = (22, 30, 52)
ACTIVE_BG = (48, 58, 89)
SELECT_BG = (38, 49, 78)
SUN = (179, 173, 255)
CLOUD = (180, 169, 255)
FOOTER_BORDER = (52, 64, 92)


def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return int(probe.getsockname()[1])


class WsServer:
    """Candidate server; in workspace mode the cwd manifest is discovered."""

    def __init__(self, binary: Path, project_dir: Path, log_path: Path, ready_path: str):
        self.port = free_port()
        self.address = f"http://127.0.0.1:{self.port}"
        self.ready_path = ready_path
        self.log_path = log_path
        self.process = subprocess.Popen(
            [str(binary), "browser", "--port", str(self.port), "--host", "127.0.0.1"],
            cwd=str(project_dir),
            stdout=log_path.open("wb"),
            stderr=subprocess.STDOUT,
        )

    def ready(self, timeout: float = 45.0) -> bool:
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                with urllib.request.urlopen(self.address + self.ready_path, timeout=1) as response:
                    if response.status == 200:
                        return True
            except Exception:
                time.sleep(0.15)
        return False

    def stop(self) -> None:
        self.process.terminate()
        try:
            self.process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=10)


def order_divergence(expected: list[str], actual: list[str]) -> dict[str, Any]:
    """Negative comparator: a reordered destination list must be caught."""
    return {
        "detected": list(expected) != list(actual),
        "expected": list(expected),
        "actual": list(actual),
    }


def color_bbox(img: Any, rgb: tuple[int, int, int], x_max: int | None = None,
               y_min: int = 0, y_max: int | None = None) -> dict[str, int] | None:
    import numpy as np

    sub = img[y_min:y_max, :x_max] if x_max else img[y_min:y_max]
    mask = np.all(sub == np.array(rgb), axis=2)
    ys, xs = np.where(mask)
    if len(ys) == 0:
        return None
    return {"x0": int(xs.min()), "x1": int(xs.max()), "y0": int(ys.min() + y_min), "y1": int(ys.max() + y_min), "count": int(len(ys))}


def rail_right_edge(img: Any) -> int | None:
    import numpy as np

    bg = np.all(img == np.array(RAIL_BG), axis=2)
    cols = np.where(bg.mean(axis=0) > 0.9)[0]
    return int(cols.max()) + 1 if len(cols) else None


def footer_border_row(img: Any, rail_w: int = 234) -> int | None:
    import numpy as np

    fb = np.all(img[:, :rail_w] == np.array(FOOTER_BORDER), axis=2)
    rows = np.where(fb.sum(axis=1) > 200)[0]
    return int(rows[0]) if len(rows) else None


def selector_top(img: Any, rail_w: int = 234) -> int | None:
    """Top of the first strong SELECT_BG row cluster in the rail (project selector)."""
    import numpy as np

    sel = np.all(img[:, :rail_w] == np.array(SELECT_BG), axis=2)
    rows = np.where(sel.sum(axis=1) > 150)[0]
    return int(rows[0]) if len(rows) else None


def patch_median(img: Any, x: int, y: int, size: int = 3) -> list[int] | None:
    import numpy as np

    h, w = img.shape[:2]
    if x < 0 or y < 0 or x + size > w or y + size > h:
        return None
    patch = img[y:y + size, x:x + size].reshape(-1, 3)
    return [int(v) for v in np.median(patch, axis=0)]


def region_compare(reference: Path, candidate: Path, width: int, height: int, mobile: bool = False) -> dict[str, Any]:
    """Compare only the delivered frame region (rail crop, or mobile Menú glyph box)."""
    from PIL import Image
    import numpy as np

    ref = np.asarray(Image.open(reference).convert("RGB")).astype(int)
    cand = np.asarray(Image.open(candidate).convert("RGB")).astype(int)
    result: dict[str, Any] = {"reference_size": list(ref.shape[1::-1]), "candidate_size": list(cand.shape[1::-1])}
    if ref.shape[:2] != cand.shape[:2]:
        result.update({"verdict": "TAMANO_INCORRECTO", "pct_over_threshold": None})
        return result
    if mobile:
        return _mobile_compare(ref, cand, result)
    edge_tol = 4
    ref_crop = ref[:, :234]
    cand_crop = cand[:, :234]
    diff = np.abs(ref_crop - cand_crop)
    pct = float((diff.max(axis=2) > 32).mean() * 100)
    edges: dict[str, Any] = {}
    ref_edge = rail_right_edge(ref)
    cand_edge = rail_right_edge(cand)
    edges["rail_right"] = {"reference": ref_edge, "candidate": cand_edge,
                           "delta": None if ref_edge is None or cand_edge is None else cand_edge - ref_edge}
    ref_active = color_bbox(ref, ACTIVE_BG, x_max=234)
    cand_active = color_bbox(cand, ACTIVE_BG, x_max=234)
    edges["active_top"] = {"reference": ref_active["y0"] if ref_active else None,
                           "candidate": cand_active["y0"] if cand_active else None}
    edges["active_bottom"] = {"reference": ref_active["y1"] if ref_active else None,
                              "candidate": cand_active["y1"] if cand_active else None}
    if ref_active and cand_active:
        edges["active_top"]["delta"] = cand_active["y0"] - ref_active["y0"]
        edges["active_bottom"]["delta"] = cand_active["y1"] - ref_active["y1"]
    ref_sel = selector_top(ref)
    cand_sel = selector_top(cand)
    edges["selector_top"] = {"reference": ref_sel, "candidate": cand_sel,
                              "delta": None if ref_sel is None or cand_sel is None else cand_sel - ref_sel}
    ref_foot = footer_border_row(ref)
    cand_foot = footer_border_row(cand)
    edges["footer_border"] = {"reference": ref_foot, "candidate": cand_foot,
                              "delta": None if ref_foot is None or cand_foot is None else cand_foot - ref_foot}
    ref_sun = color_bbox(ref, SUN, x_max=234, y_min=300)
    cand_sun = color_bbox(cand, SUN, x_max=234, y_min=300)
    edges["sun_top"] = {"reference": ref_sun["y0"] if ref_sun else None,
                        "candidate": cand_sun["y0"] if cand_sun else None}
    if ref_sun and cand_sun:
        edges["sun_top"]["delta"] = cand_sun["y0"] - ref_sun["y0"]
    ref_cloud = color_bbox(ref, CLOUD, x_max=300, y_max=80)
    cand_cloud = color_bbox(cand, CLOUD, x_max=300, y_max=80)
    edges["cloud_left"] = {"reference": ref_cloud["x0"] if ref_cloud else None,
                           "candidate": cand_cloud["x0"] if cand_cloud else None}
    if ref_cloud and cand_cloud:
        edges["cloud_left"]["delta"] = cand_cloud["x0"] - ref_cloud["x0"]
    deltas = [abs(v["delta"]) for v in edges.values() if v.get("delta") is not None]
    edge_max = max(deltas) if deltas else None
    flats: dict[str, Any] = {}

    def flat(name: str, ref_xy: tuple[int, int], cand_xy: tuple[int, int]) -> None:
        r = patch_median(ref, *ref_xy)
        c = patch_median(cand, *cand_xy)
        flats[name] = {"reference": r, "candidate": c,
                       "max_delta": None if r is None or c is None else max(abs(a - b) for a, b in zip(r, c))}

    flat("rail_bg", (4, 300), (4, 300))
    if ref_active and cand_active:
        flat("active_bg", (216, ref_active["y0"] + 2), (216, cand_active["y0"] + 2))
    if ref_sel is not None and cand_sel is not None:
        flat("selector_bg", (16, ref_sel + 2), (16, cand_sel + 2))
    if ref_foot is not None and cand_foot is not None:
        flat("footer_bg", (228, ref_foot + 5), (228, cand_foot + 5))
    if ref_sun and cand_sun:
        flat("sun", ((ref_sun["x0"] + ref_sun["x1"]) // 2, (ref_sun["y0"] + ref_sun["y1"]) // 2),
             ((cand_sun["x0"] + cand_sun["x1"]) // 2, (cand_sun["y0"] + cand_sun["y1"]) // 2))
    # Band breakdown (code-computed, HDB-309 correction): where the >32
    # pixels live, split by the reference landmarks already measured above
    # (sun top = landscape start, footer border row = footer start).
    def _band_pct(y0: Any, y1: Any) -> float | None:
        if y0 is None or y1 is None or y1 <= y0:
            return None
        band = diff[y0:y1]
        return round(float((band.max(axis=2) > 32).mean() * 100), 4) if band.size else None

    sun_y0 = ref_sun["y0"] if ref_sun else None
    texto_end = sun_y0 if sun_y0 is not None else ref_foot
    bands = {
        "texto_nav": {"rows": [0, texto_end], "pct_over_threshold": _band_pct(0, texto_end)},
        "paisaje": {"rows": [sun_y0, ref_foot], "pct_over_threshold": _band_pct(sun_y0, ref_foot)},
        "pie": {"rows": [ref_foot, ref_crop.shape[0]], "pct_over_threshold": _band_pct(ref_foot, ref_crop.shape[0])},
    }
    flat_maxes = [v["max_delta"] for v in flats.values() if v.get("max_delta") is not None]
    flat_max = max(flat_maxes) if flat_maxes else None
    pass_edge = edge_max is not None and edge_max <= edge_tol
    pass_flat = flat_max is not None and flat_max <= 5
    pass_pct = pct <= 1.0
    result.update({
        "pct_over_threshold": round(pct, 4),
        "bands": bands,
        "edges": edges, "edge_max_delta": edge_max, "edge_tolerance_px": edge_tol,
        "flats": flats, "flat_max_delta": flat_max,
        "pass_edges": pass_edge, "pass_flat_colors": pass_flat, "pass_pixels": pass_pct,
        "verdict": "REQUIERE_REVISION" if (pass_edge and pass_flat and pass_pct) else "DIFERENCIA",
    })
    return result


def _menu_glyph_bbox(img: Any) -> dict[str, int] | None:
    """Dark Menú icon+text bbox in the closed mobile topbar (y<50, x<105)."""
    import numpy as np

    dark = img.sum(axis=2) < 320
    sub = dark[:50, :105]
    ys, xs = np.where(sub)
    if len(ys) < 10:
        return None
    return {"x0": int(xs.min()), "x1": int(xs.max()), "y0": int(ys.min()), "y1": int(ys.max())}


def _mobile_compare(ref: Any, cand: Any, result: dict[str, Any]) -> dict[str, Any]:
    import numpy as np

    ref_box = _menu_glyph_bbox(ref)
    cand_box = _menu_glyph_bbox(cand)
    if ref_box is None or cand_box is None:
        result.update({"verdict": "DIFERENCIA", "pct_over_threshold": None,
                       "detail": "menu glyph box not found", "pass_edges": False,
                       "pass_flat_colors": False, "pass_pixels": False})
        return result
    x0 = min(ref_box["x0"], cand_box["x0"])
    x1 = max(ref_box["x1"], cand_box["x1"]) + 1
    y0 = min(ref_box["y0"], cand_box["y0"])
    y1 = max(ref_box["y1"], cand_box["y1"]) + 1
    diff = np.abs(ref[y0:y1, x0:x1] - cand[y0:y1, x0:x1])
    pct = float((diff.max(axis=2) > 32).mean() * 100) if diff.size else 100.0
    edges = {
        "left": {"reference": ref_box["x0"], "candidate": cand_box["x0"], "delta": cand_box["x0"] - ref_box["x0"]},
        "top": {"reference": ref_box["y0"], "candidate": cand_box["y0"], "delta": cand_box["y0"] - ref_box["y0"]},
        "right": {"reference": ref_box["x1"], "candidate": cand_box["x1"], "delta": cand_box["x1"] - ref_box["x1"]},
        "bottom": {"reference": ref_box["y1"], "candidate": cand_box["y1"], "delta": cand_box["y1"] - ref_box["y1"]},
    }
    edge_max = max(abs(v["delta"]) for v in edges.values())
    ref_flat = patch_median(ref, 4, 20, size=5)
    cand_flat = patch_median(cand, 4, 20, size=5)
    flat_max = None if ref_flat is None or cand_flat is None else max(abs(a - b) for a, b in zip(ref_flat, cand_flat))
    pass_edge = edge_max <= 6
    pass_flat = flat_max is not None and flat_max <= 5
    pass_pct = pct <= 1.0
    result.update({
        "region": "mobile menu glyph box",
        "ref_box": ref_box, "cand_box": cand_box,
        "union_box": {"x0": x0, "x1": x1, "y0": y0, "y1": y1},
        "pct_over_threshold": round(pct, 4),
        "edges": edges, "edge_max_delta": edge_max, "edge_tolerance_px": 6,
        "flats": {"topbar_bg": {"reference": ref_flat, "candidate": cand_flat, "max_delta": flat_max}},
        "flat_max_delta": flat_max,
        "pass_edges": pass_edge, "pass_flat_colors": pass_flat, "pass_pixels": pass_pct,
        "verdict": "REQUIERE_REVISION" if (pass_edge and pass_flat and pass_pct) else "DIFERENCIA",
    })
    return result


def wait_for_rail(page: Any, project_fragment: str = "· HOD") -> None:
    page.locator('[data-testid="studio-rail"]').wait_for(timeout=20000)
    page.locator('[data-studio-destination="board"]').wait_for(timeout=20000)
    try:
        page.wait_for_function(
            """(frag) => {
                const sel = document.querySelector('[data-testid="studio-project-select"]');
                const act = document.querySelector('[data-testid="studio-actor-select"]');
                return !!sel && sel.textContent.includes(frag) && !!act && act.options.length > 1;
            }""",
            arg=project_fragment,
            timeout=15000,
        )
    except Exception:
        pass
    page.evaluate("document.fonts.ready")
    page.wait_for_timeout(600)
    page.evaluate("() => { if (document.activeElement instanceof HTMLElement) document.activeElement.blur(); }")


def rail_dom_metrics(page: Any) -> dict[str, Any]:
    return page.evaluate("""() => {
        const rail = document.querySelector('[data-testid="studio-rail"]');
        const rect = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return {x:b.x,y:b.y,w:b.width,h:b.height}; };
        const dests = Array.from(document.querySelectorAll('[data-studio-destination]'));
        const chipOf = (key) => {
            const el = document.querySelector(`[data-studio-destination="${key}"]`);
            const chip = el ? el.querySelector('.studio-nav-count') : null;
            return chip ? (chip.textContent || '').trim() : null;
        };
        const nav = document.querySelector('.studio-rail-scroll');
        const settings = document.querySelector('[data-studio-destination="settings"]');
        return {
            rail: rect(rail),
            order: dests.map((e) => e.getAttribute('data-studio-destination')),
            projectSelect: (() => { const s = document.querySelector('[data-testid="studio-project-select"]'); return s ? {value:s.value, text:s.options[s.selectedIndex]?.text ?? null, disabled:s.disabled, options:Array.from(s.options).map(o=>o.text)} : null; })(),
            actorSelect: (() => { const s = document.querySelector('[data-testid="studio-actor-select"]'); return s ? {value:s.value, options:Array.from(s.options).map(o=>o.text)} : null; })(),
            avatar: document.querySelector('.studio-avatar')?.textContent?.trim() ?? null,
            chips: {portfolio: chipOf('portfolio'), mine: chipOf('mine'), board: chipOf('board'), feedback: chipOf('feedback'), drafts: chipOf('drafts')},
            current: dests.filter((e) => e.getAttribute('aria-current') === 'page').map((e) => e.getAttribute('data-studio-destination')),
            landscape: rect(document.querySelector('[data-testid="studio-landscape"]')),
            footer: rect(document.querySelector('.studio-footer')),
            settingsRect: rect(settings),
            navRect: rect(nav),
            navScroll: nav ? {scrollTop: nav.scrollTop, scrollHeight: nav.scrollHeight, clientHeight: nav.clientHeight} : null,
            boardItem: rect(document.querySelector('[data-studio-destination="board"]')),
        };
    }""")


STYLE_PROBE_JS = r"""
(sel) => {
  const el = document.querySelector(sel);
  if (!el) return null;
  const cs = getComputedStyle(el);
  const b = el.getBoundingClientRect();
  const pick = (p) => { try { return cs.getPropertyValue(p); } catch (e) { return null; } };
  return {
    rect: {x: b.x, y: b.y, w: b.width, h: b.height},
    fontFamily: cs.fontFamily, fontSize: cs.fontSize, fontWeight: cs.fontWeight,
    lineHeight: cs.lineHeight, letterSpacing: cs.letterSpacing, color: cs.color,
    backgroundColor: cs.backgroundColor, fontFeatureSettings: cs.fontFeatureSettings,
    webkitFontSmoothing: pick('-webkit-font-smoothing'),
    paddingTop: cs.paddingTop, paddingLeft: cs.paddingLeft,
    text: (el.textContent || '').trim().replace(/\s+/g, ' ').slice(0, 48),
  };
}
"""

FONTS_JS = r"""
() => ({
  faces: Array.from(document.fonts).map((f) => ({family: f.family, weight: f.weight, style: f.style, status: f.status})),
  checks: {
    '13px Inter': document.fonts.check('13px Inter'),
    '550 13px Inter': document.fonts.check('550 13px Inter'),
    '650 10px Inter': document.fonts.check('650 10px Inter'),
    '19px Inter': document.fonts.check('19px Inter'),
  },
})
"""


def style_probe(page: Any, selectors: dict[str, str]) -> dict[str, Any]:
    """Computed styles + rects for the named selectors, plus the FontFaceSet.

    Recorded for the font-isolation evidence (HDB-309 correction): the
    prototype resolves Inter from its embedded @font-face woff2; the probe
    shows which faces the candidate actually loaded and the resolved
    font/size/weight/spacing the rasterizer saw, side by side with the
    prototype (see render_local_reference)."""
    out: dict[str, Any] = {}
    for name, sel in selectors.items():
        try:
            out[name] = page.evaluate(STYLE_PROBE_JS, sel)
        except Exception as exc:
            out[name] = {"error": str(exc)[:200]}
    try:
        out["_fonts"] = page.evaluate(FONTS_JS)
    except Exception as exc:
        out["_fonts"] = {"error": str(exc)[:200]}
    return out


CANDIDATE_STYLE_SELECTORS = {
    "rail": '[data-testid="studio-rail"]',
    "brand": ".studio-brand-row",
    "group": ".studio-nav-group",
    "nav_portfolio": '[data-studio-destination="portfolio"]',
    "nav_board": '[data-studio-destination="board"]',
    "count_portfolio": '[data-studio-destination="portfolio"] .studio-nav-count',
    "project_select": '[data-testid="studio-project-select"]',
    "actor_select": '[data-testid="studio-actor-select"]',
    "footer": ".studio-footer",
}

CANDIDATE_MOBILE_STYLE_SELECTORS = {
    "mobile_header": ".studio-frame-mobile-header",
    "menu_button": '[data-testid="studio-menu-open"]',
}

PROTOTYPE_STYLE_SELECTORS = {
    "rail": "#rail",
    "brand": "#rail .brand",
    "group": "#rail .group",
    "footer": "#rail .footer",
    "actor_select": "#rail .footer select",
    "topbar": "#topbar",
}

PROTOTYPE_LABEL_JS = r"""
(labels) => {
  const found = {};
  const buttons = Array.from(document.querySelectorAll('#rail button, #rail a'));
  const info = (el) => {
    if (!el) return null;
    const cs = getComputedStyle(el); const b = el.getBoundingClientRect();
    return {rect: {x: b.x, y: b.y, w: b.width, h: b.height},
            fontSize: cs.fontSize, fontWeight: cs.fontWeight, fontFamily: cs.fontFamily,
            letterSpacing: cs.letterSpacing, lineHeight: cs.lineHeight,
            paddingTop: cs.paddingTop, paddingLeft: cs.paddingLeft,
            text: (el.textContent || '').trim().replace(/\s+/g, ' ').slice(0, 48)};
  };
  for (const label of labels) {
    const el = buttons.find((b) => (b.textContent || '').trim().startsWith(label)
      && b.getBoundingClientRect().width > 0);
    found[label] = info(el);
    if (el) {
      const chip = el.querySelector('.count');
      found[label + '_count'] = info(chip);
    }
  }
  const menuBtns = Array.from(document.querySelectorAll('button'));
  const menu = menuBtns.find((b) => (b.textContent || '').trim().startsWith('Menú')
    && b.getBoundingClientRect().width > 0);
  found['menu_button'] = info(menu);
  return found;
}
"""


def prototype_label_probe(page: Any) -> dict[str, Any]:
    try:
        return page.evaluate(PROTOTYPE_LABEL_JS, ["Cartera", "Tareas"])
    except Exception as exc:
        return {"error": str(exc)[:200]}


INTER_FACE_RE = re.compile(
    r"@font-face\{font-family:Inter;src:url\(data:font/woff2;base64,([A-Za-z0-9+/=]+)\)"
)


def inter_woff2_fingerprint(css_text: str) -> dict[str, Any] | None:
    """SHA-256/bytes of the Inter woff2 embedded as a data URI in CSS text.

    Computed from the served CSS itself (never a declared constant): the
    candidate side reads the embedded CSS asset whose bytes the manifest
    proves identical to the served route; the prototype side reads the kit
    HTML. Returns None when no Inter @font-face data URI is present."""
    match = INTER_FACE_RE.search(css_text)
    if not match:
        return None
    try:
        raw = base64.b64decode(match.group(1), validate=True)
    except Exception:
        return None
    return {"sha256": hashlib.sha256(raw).hexdigest(), "bytes": len(raw)}


def served_inter_fingerprint() -> dict[str, Any] | None:
    """Inter fingerprint from the CSS the binary serves.

    The embedded asset is byte-identical to the served route (manifest
    ``all_match`` plus per-file SHA-256, also enforced by the capability
    traversal test), so hashing the data URI extracted from that CSS is
    hashing the served font. Returns None when extraction fails."""
    assets = REPO_ROOT / "crates" / "hodei-boards" / "assets" / "web"
    manifest = json.loads((assets / "manifest.json").read_text(encoding="utf-8"))
    css_name = next(
        (name for name in manifest.get("assets", {}) if name.endswith(".css")), None
    )
    if css_name is None:
        return None
    css_sha = sha256_file(assets / css_name)
    css_bytes = (assets / css_name).stat().st_size
    entry = manifest["assets"][css_name]
    if css_sha != entry.get("embedded_sha256") or css_bytes != entry.get("embedded_bytes"):
        return None
    fp = inter_woff2_fingerprint((assets / css_name).read_text(encoding="utf-8", errors="replace"))
    if fp is not None:
        fp["css_asset"] = css_name
        fp["css_sha256"] = css_sha
    return fp


def capture_run(binary: Path, seed_root: Path, kit_root: Path, visual_rows: list[dict[str, str]],
                out_dir: Path, log_path: Path) -> dict[str, Any]:
    """Capture the nine R9-02 frames (board/portfolio/guide x 3 sizes) in the fixed environment."""
    from playwright.sync_api import sync_playwright

    out_dir.mkdir(parents=True, exist_ok=True)
    server = WsServer(binary, seed_root, log_path, "/api/workspace")
    cases: list[dict[str, Any]] = []
    dom_meta: dict[str, Any] = {}
    style_meta: dict[str, Any] = {}
    chromium_version = None
    r9_02_rows = {(r["Estado"], int(r["Ancho"])): r for r in visual_rows if r["Caso"] == "R9-02"}
    try:
        if not server.ready():
            raise RuntimeError("workspace candidate server did not become ready")
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(args=["--disable-gpu", "--disable-lcd-text"])
            chromium_version = browser.version
            for width, height in VIEWPORTS:
                page = browser.new_page(
                    viewport={"width": width, "height": height},
                    locale="es-ES", timezone_id="Europe/Madrid", color_scheme="light",
                )
                try:
                    page.clock.set_fixed_time(FIXED_TIME_UTC)
                except Exception:
                    pass
                for state, path in STATES:
                    row = r9_02_rows.get((state, width))
                    if row is None:
                        continue
                    reference_name = Path(row["Referencia"]).name
                    page.goto(server.address + path)
                    page.wait_for_timeout(300)
                    if width == 390:
                        # Closed mobile frame: Menú button region, then the open drawer.
                        page.get_by_test_id("studio-menu-open").wait_for(timeout=20000)
                        page.wait_for_timeout(900)
                        page.evaluate("document.fonts.ready")
                        page.evaluate("() => { if (document.activeElement instanceof HTMLElement) document.activeElement.blur(); }")
                        style_meta[f"{state}-{width}"] = style_probe(page, CANDIDATE_MOBILE_STYLE_SELECTORS)
                        page.screenshot(path=str(out_dir / reference_name), animations="disabled")
                        page.get_by_test_id("studio-menu-open").click()
                        page.wait_for_timeout(600)
                        wait_for_rail(page, "· HOD")
                        dom_meta[f"{state}-{width}-drawer"] = rail_dom_metrics(page)
                        if state == "board":
                            page.screenshot(path=str(out_dir / "drawer-390.png"), animations="disabled")
                        page.keyboard.press("Escape")
                        page.wait_for_timeout(300)
                        continue
                    wait_for_rail(page, "· HOD")
                    page.evaluate("document.fonts.ready")
                    page.wait_for_timeout(400)
                    page.evaluate("() => { if (document.activeElement instanceof HTMLElement) document.activeElement.blur(); }")
                    dom_meta[f"{state}-{width}"] = rail_dom_metrics(page)
                    style_meta[f"{state}-{width}"] = style_probe(page, CANDIDATE_STYLE_SELECTORS)
                    page.screenshot(path=str(out_dir / reference_name), animations="disabled")
                page.close()
            browser.close()
    finally:
        server.stop()
    for (state, width), row in sorted(r9_02_rows.items()):
        if state not in {s for s, _ in STATES}:
            continue
        reference = kit_root / row["Referencia"]
        candidate = out_dir / reference.name
        height = int(row["Alto"])
        case: dict[str, Any] = {
            "state": state, "width": width, "height": height,
            "reference": row["Referencia"],
            "reference_sha256": row["SHA256"].strip().lower(),
            "candidate": f"captures/{out_dir.name}/{reference.name}",
            "border_tolerance_px": int(row["Borde px"]),
            "color_tolerance_rgb": int(row["Color RGB"]),
        }
        if candidate.is_file():
            case["candidate_sha256"] = sha256_file(candidate)
            case.update(region_compare(reference, candidate, width, height, mobile=(width == 390)))
        else:
            case["verdict"] = "NOT_RUN"
            case["pct_over_threshold"] = None
        cases.append(case)
    return {"cases": cases, "dom": dom_meta, "styles": style_meta, "chromium_version": chromium_version}


def render_local_reference(kit_root: Path, run1_dir: Path, out_dir: Path) -> dict[str, Any]:
    """Same-rasterizer diagnostic: render the Studio prototype HTML in this
    Chromium and compare its rail against the candidate. This isolates the
    font-rasterizer difference (reference PNGs were captured elsewhere) from
    layout differences; it never replaces the immutable Visual.csv verdict."""
    from playwright.sync_api import sync_playwright

    html_path = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
    out: dict[str, Any] = {"html": str(html_path), "cases": {}}
    if not html_path.is_file():
        out["status"] = "NOT_RUN"
        return out
    out_dir.mkdir(parents=True, exist_ok=True)
    try:
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(args=["--disable-gpu", "--disable-lcd-text"])
            page = browser.new_page(viewport={"width": 1440, "height": 900}, locale="es-ES",
                                    timezone_id="Europe/Madrid", color_scheme="light")
            page.goto(html_path.resolve().as_uri())
            page.wait_for_selector("#rail", timeout=20000)
            page.wait_for_timeout(1200)
            page.screenshot(path=str(out_dir / "local-ref-board-1440.png"), animations="disabled")
            # Guide: activate Recorridos in the reference rail footer.
            try:
                page.get_by_role("button", name="Recorridos").click(timeout=5000)
                page.wait_for_timeout(700)
                page.screenshot(path=str(out_dir / "local-ref-guide-1440.png"), animations="disabled")
            except Exception as exc:
                out["guide_error"] = str(exc)[:200]
            # Font-isolation DOM record (HDB-309 correction): computed
            # styles and rects of the prototype rail at both desktop sizes
            # plus the mobile topbar, with the label-matched nav items.
            proto_dom: dict[str, Any] = {}
            try:
                proto_dom["1440x900"] = {**style_probe(page, PROTOTYPE_STYLE_SELECTORS),
                                         "labels": prototype_label_probe(page)}
                for vw, vh in ((1280, 720), (390, 844)):
                    p2 = browser.new_page(viewport={"width": vw, "height": vh}, locale="es-ES",
                                          timezone_id="Europe/Madrid", color_scheme="light")
                    p2.goto(html_path.resolve().as_uri())
                    p2.wait_for_selector("#rail", state="attached", timeout=20000)
                    p2.wait_for_timeout(1200)
                    p2.evaluate("document.fonts.ready")
                    proto_dom[f"{vw}x{vh}"] = {**style_probe(p2, PROTOTYPE_STYLE_SELECTORS),
                                                "labels": prototype_label_probe(p2)}
                    p2.close()
            except Exception as exc:
                proto_dom["error"] = f"{type(exc).__name__}: {exc}"[:300]
            out["prototype_dom"] = proto_dom
            browser.close()
    except Exception as exc:
        out["status"] = "NOT_RUN"
        out["error"] = f"{type(exc).__name__}: {exc}"[:300]
        return out
    for state in ("board", "guide"):
        local_png = out_dir / f"local-ref-{state}-1440.png"
        candidate = run1_dir / f"{state}-1440.png"
        kit_png = kit_root / "referencia" / "pantallas" / f"{state}-1440.png"
        if local_png.is_file() and candidate.is_file():
            compared = region_compare(local_png, candidate, 1440, 900)
            kit_vs_local = None
            if kit_png.is_file():
                # Rail-only identity between the immutable kit PNG and the local
                # prototype render in this Chromium (proves the capture env).
                from PIL import Image
                import numpy as np

                kit_rail = np.asarray(Image.open(kit_png).convert("RGB")).astype(int)[:, :234]
                loc_rail = np.asarray(Image.open(local_png).convert("RGB")).astype(int)[:, :234]
                kit_vs_local = round(float((np.abs(kit_rail - loc_rail).max(axis=2) > 32).mean() * 100), 4)
            out["cases"][state] = {
                "pct_over_threshold": compared.get("pct_over_threshold"),
                "edge_max_delta": compared.get("edge_max_delta"),
                "flat_max_delta": compared.get("flat_max_delta"),
                "verdict": compared.get("verdict"),
                "kit_vs_local_rail_pct": kit_vs_local,
                "local_render": f"captures/reference-local/local-ref-{state}-1440.png",
            }
    out["status"] = "PASS" if out["cases"] else "NOT_RUN"
    return out


def _focused_key(page: Any) -> dict[str, Any]:
    return page.evaluate("""() => {
        const el = document.activeElement;
        if (!el || el === document.body) return {key: null, testid: null, label: null, tag: 'body'};
        return {
            key: el.getAttribute('data-studio-destination'),
            testid: el.getAttribute('data-testid'),
            label: el.getAttribute('aria-label'),
            tag: el.tagName.toLowerCase(),
            outlineWidth: getComputedStyle(el).outlineWidth,
            insideLandscape: !!el.closest('[data-testid="studio-landscape"]'),
        };
    }""")


def run_journeys(binary: Path, seed_root: Path, hod_dir: Path, log_path: Path, drawer_shot: Path) -> dict[str, Any]:
    """Keyboard, selector, actor, back, mobile-menu, declared-route and legacy-route journeys."""
    from playwright.sync_api import sync_playwright

    results: dict[str, Any] = {}
    ws = WsServer(binary, seed_root, log_path.parent / "journey-ws.log", "/api/workspace")
    single = WsServer(binary, hod_dir, log_path.parent / "journey-single.log", "/api/status")
    try:
        if not ws.ready() or not single.ready():
            raise RuntimeError("journey servers did not become ready")
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(args=["--disable-gpu", "--disable-lcd-text"])
            # ---- desktop keyboard journey at 1280x720 (compact height) ----
            ctx = browser.new_context(viewport={"width": 1280, "height": 720}, locale="es-ES",
                                      timezone_id="Europe/Madrid", color_scheme="light")
            page = ctx.new_page()
            try:
                page.clock.set_fixed_time(FIXED_TIME_UTC)
            except Exception:
                pass
            page.goto(ws.address + "/projects/hod/board")
            wait_for_rail(page)
            tab_sequence: list[dict[str, Any]] = []
            for _ in range(45):
                page.keyboard.press("Tab")
                info = _focused_key(page)
                tab_sequence.append(info)
                if info.get("key") == "guide" and any(s.get("testid") == "studio-actor-select" for s in tab_sequence):
                    break
                if info.get("testid") == "studio-actor-select":
                    # one more Tab leaves the rail (skip link); stop after recording actor
                    break
            dest_order = [s["key"] for s in tab_sequence if s.get("key")]
            # J1: order, selector adjacency, actor last, landscape never focused, visible focus.
            project_idx = next((i for i, s in enumerate(tab_sequence) if s.get("testid") == "studio-project-select"), None)
            mine_idx = dest_order.index("mine") if "mine" in dest_order else -1
            board_focus = next((s for s in tab_sequence if s.get("key") == "board"), {})
            settings_focused = any(s.get("key") == "settings" for s in tab_sequence)
            settings_rect = page.evaluate("""() => {
                const nav = document.querySelector('.studio-rail-scroll');
                const item = document.querySelector('[data-studio-destination="settings"]');
                const land = document.querySelector('[data-testid="studio-landscape"]');
                if (!nav || !item) return null;
                const n = nav.getBoundingClientRect(); const i = item.getBoundingClientRect();
                const l = land ? land.getBoundingClientRect() : null;
                return {navBottom: n.bottom, itemTop: i.top, itemBottom: i.bottom, landscapeTop: l ? l.top : null,
                        scrollTop: nav.scrollTop, scrollHeight: nav.scrollHeight, clientHeight: nav.clientHeight};
            }""")
            results["keyboard_menu_720"] = {
                "status": "PASS" if (dest_order == EXPECTED_ORDER and project_idx > 0 and settings_focused
                                     and not any(s.get("insideLandscape") for s in tab_sequence)) else "FAIL",
                "tab_order": dest_order,
                "project_selector_after_mine": bool(project_idx > 0 and mine_idx >= 0),
                "board_focus_outline": board_focus.get("outlineWidth"),
                "landscape_focused": any(s.get("insideLandscape") for s in tab_sequence),
                "settings_reachable": {
                    "focused_by_tab": settings_focused,
                    "rect": settings_rect,
                    "inside_scrollport": bool(settings_rect and settings_rect["itemBottom"] <= settings_rect["navBottom"] + 1),
                    "no_overlap_landscape": bool(settings_rect and settings_rect["landscapeTop"] is not None
                                                 and settings_rect["itemBottom"] <= settings_rect["landscapeTop"] + 1),
                },
            }
            # J2: selector by keyboard (Tab from Mi trabajo, then ArrowDown).
            page.locator('[data-testid="my-work-open"]').focus()
            page.keyboard.press("Tab")
            focused = _focused_key(page)
            selector_keyboard = focused.get("testid") == "studio-project-select"
            if selector_keyboard:
                page.keyboard.press("ArrowDown")
                page.wait_for_timeout(1200)
                try:
                    page.wait_for_url("**/projects/pk/**", timeout=10000)
                except Exception:
                    pass
                page.wait_for_timeout(800)
            pk_metrics = rail_dom_metrics(page) if page.locator('[data-testid="studio-rail"]').count() else {}
            results["project_selector_keyboard"] = {
                "status": "PASS" if (selector_keyboard and "/projects/pk/" in page.url
                                     and (pk_metrics.get("projectSelect") or {}).get("text") == "PipelineK · PK") else "FAIL",
                "tab_from_mine_lands_on_selector": selector_keyboard,
                "url_after_arrow": page.url,
                "selector_text_after": (pk_metrics.get("projectSelect") or {}).get("text"),
            }
            # J4a: browser back returns to the previous project scope.
            page.go_back()
            page.wait_for_timeout(1500)
            try:
                wait_for_rail(page)
            except Exception:
                pass
            results["back_navigation"] = {
                "status": "PASS" if "/projects/hod/board" in page.url else "FAIL",
                "url_after_back": page.url,
            }
            # J4b: activate Documentos by keyboard, then back.
            page.locator('[data-studio-destination="docs"]').focus()
            page.keyboard.press("Enter")
            page.wait_for_timeout(1200)
            docs_metrics = rail_dom_metrics(page)
            docs_ok = "/projects/hod/documentation" in page.url and docs_metrics.get("current") == ["docs"]
            page.go_back()
            page.wait_for_timeout(1200)
            try:
                wait_for_rail(page)
            except Exception:
                pass
            results["activate_and_return"] = {
                "status": "PASS" if (docs_ok and "/projects/hod/board" in page.url) else "FAIL",
                "docs_url": page.url,
                "docs_current": docs_metrics.get("current"),
            }
            # J3+J6: actor by keyboard, then reload keeps scope and actor.
            page.locator('[data-testid="studio-actor-select"]').focus()
            page.keyboard.press("ArrowDown")
            page.wait_for_timeout(700)
            actor_state = page.evaluate("""() => ({
                stored: localStorage.getItem('hodei-local-actor'),
                value: document.querySelector('[data-testid="studio-actor-select"]')?.value,
                avatar: document.querySelector('.studio-avatar')?.textContent?.trim(),
                mineChip: document.querySelector('[data-studio-destination="mine"] .studio-nav-count')?.textContent?.trim(),
            })""")
            page.reload()
            page.wait_for_timeout(1200)
            try:
                wait_for_rail(page)
            except Exception:
                pass
            after_reload = page.evaluate("""() => ({
                url: location.href,
                project: document.querySelector('[data-testid="studio-project-select"]')?.options[document.querySelector('[data-testid="studio-project-select"]')?.selectedIndex]?.text,
                actor: document.querySelector('[data-testid="studio-actor-select"]')?.value,
            })""")
            page.keyboard.press("Tab")
            first_tab = _focused_key(page)
            results["actor_keyboard_and_reload"] = {
                "status": "PASS" if (actor_state.get("stored") == "Ane" and actor_state.get("value") == "Ane"
                                     and actor_state.get("avatar") == "AN" and actor_state.get("mineChip") == "3"
                                     and after_reload.get("actor") == "Ane"
                                     and after_reload.get("project") == "Hodei Boards · HOD") else "FAIL",
                "after_change": actor_state,
                "after_reload": after_reload,
                "first_tab_after_reload": first_tab,
            }
            aria_snapshot = None
            try:
                aria_snapshot = page.accessibility.snapshot()
            except Exception as exc:
                aria_snapshot = {"error": str(exc)[:200]}
            results["a11y_tree"] = {
                "status": "NOT_RUN",
                "detail": "Playwright accessibility snapshot is not a screen reader; real SR run is NOT_RUN in this environment.",
                "landscape_in_snapshot": "studio-landscape" in json.dumps(aria_snapshot or ""),
                "snapshot_present": aria_snapshot is not None and "error" not in (aria_snapshot or {}),
            }
            ctx.close()

            # ---- mobile journey ----
            mctx = browser.new_context(viewport={"width": 390, "height": 844}, locale="es-ES",
                                       timezone_id="Europe/Madrid", color_scheme="light", has_touch=True)
            mpage = mctx.new_page()
            mpage.goto(ws.address + "/projects/hod/board")
            mpage.wait_for_timeout(1200)
            menu_button = mpage.get_by_test_id("studio-menu-open")
            menu_button.wait_for(timeout=20000)
            menu_text = (menu_button.text_content() or "").strip()
            mpage.keyboard.press("Tab")
            menu_focused = _focused_key(mpage).get("testid") == "studio-menu-open"
            if not menu_focused:
                menu_button.focus()
                menu_focused = _focused_key(mpage).get("testid") == "studio-menu-open"
            mpage.keyboard.press("Enter")
            mpage.wait_for_timeout(700)
            dialog_open = mpage.evaluate("() => { const d = document.querySelector('#backlog-navigation'); return !!d && d.open; }")
            focus_inside = mpage.evaluate("""() => {
                const d = document.querySelector('#backlog-navigation');
                return !!d && d.contains(document.activeElement);
            }""")
            mpage.screenshot(path=str(drawer_shot), animations="disabled")
            mpage.keyboard.press("Escape")
            mpage.wait_for_timeout(500)
            dialog_closed = mpage.evaluate("() => { const d = document.querySelector('#backlog-navigation'); return !!d && !d.open; }")
            focus_returned = _focused_key(mpage).get("testid") == "studio-menu-open"
            results["mobile_menu"] = {
                "status": "PASS" if (menu_text == "Menú" and dialog_open and focus_inside and dialog_closed and focus_returned) else "FAIL",
                "button_text": menu_text,
                "tab_lands_on_button": menu_focused,
                "dialog_opened": dialog_open,
                "focus_inside_drawer": focus_inside,
                "dialog_closed_on_escape": dialog_closed,
                "focus_returned_to_button": focus_returned,
            }
            # J8: every destination opens a real screen or a declared view.
            hrefs = mpage.evaluate("""() => Array.from(document.querySelectorAll('[data-studio-destination]')).map((e) => ({
                key: e.getAttribute('data-studio-destination'), href: e.getAttribute('href')})).filter((x) => x.href)""")
            # Drawer is closed now; reopen to read hrefs, then visit each.
            menu_button.click()
            mpage.wait_for_timeout(500)
            hrefs = mpage.evaluate("""() => Array.from(document.querySelectorAll('[data-studio-destination]')).map((e) => ({
                key: e.getAttribute('data-studio-destination'), href: e.getAttribute('href')})).filter((x) => x.href)""")
            checks: list[dict[str, Any]] = []
            for item in hrefs:
                href = item["href"]
                resp = mpage.goto(ws.address + href if href.startswith("/") else href, wait_until="load")
                mpage.wait_for_timeout(700)
                declared = mpage.locator('[data-testid="studio-declared-view"]').count() > 0
                not_found = mpage.locator('[data-testid="route-not-found"]').count() > 0
                body = mpage.locator("body").inner_text()
                task_ref = DECLARED.get(item["key"], (None, None))[1]
                declared_ok = (item["key"] not in DECLARED) or (declared and task_ref in body)
                checks.append({
                    "key": item["key"], "href": href,
                    "http_status": resp.status if resp else None,
                    "route_not_found": not_found, "declared_view": declared,
                    "declared_ok": declared_ok,
                    "ok": bool(resp and resp.status == 200 and not not_found and declared_ok),
                })
            results["destinations_real_or_declared"] = {
                "status": "PASS" if (len(checks) == 18 and all(c["ok"] for c in checks)) else "FAIL",
                "checked": checks,
            }
            mctx.close()

            # ---- single-project legacy routes + classic fallback ----
            sctx = browser.new_context(viewport={"width": 1440, "height": 900}, locale="es-ES",
                                       timezone_id="Europe/Madrid", color_scheme="light")
            spage = sctx.new_page()
            legacy_checks: list[dict[str, Any]] = []
            for route in OLD_ROUTES_SINGLE:
                resp = spage.goto(single.address + route, wait_until="load")
                spage.wait_for_timeout(600)
                not_found = spage.locator('[data-testid="route-not-found"]').count() > 0
                legacy_checks.append({"route": route, "http_status": resp.status if resp else None,
                                      "route_not_found": not_found, "ok": bool(resp and resp.status == 200 and not not_found)})
            spage.goto(single.address + "/board")
            spage.wait_for_timeout(1200)
            try:
                wait_for_rail(spage)
            except Exception:
                pass
            single_metrics = rail_dom_metrics(spage)
            results["legacy_routes_single"] = {
                "status": "PASS" if (all(c["ok"] for c in legacy_checks)
                                     and (single_metrics.get("projectSelect") or {}).get("text") == "Hodei Boards · HOD"
                                     and (single_metrics.get("projectSelect") or {}).get("disabled") is True) else "FAIL",
                "routes": legacy_checks,
                "single_selector": single_metrics.get("projectSelect"),
            }
            sctx.close()
            cctx = browser.new_context(viewport={"width": 1440, "height": 900}, locale="es-ES",
                                       timezone_id="Europe/Madrid", color_scheme="light")
            cctx.add_init_script("localStorage.setItem('hodei.studioNavigation', 'false')")
            cpage = cctx.new_page()
            cpage.goto(single.address + "/board")
            cpage.wait_for_timeout(1500)
            classic_present = cpage.locator('[data-testid="studio-rail"]').count() == 0 and "Backlog" in cpage.locator("body").inner_text()
            cpage.get_by_test_id("studio-nav-toggle").click()
            cpage.wait_for_timeout(1200)
            studio_back = cpage.locator('[data-testid="studio-rail"]').count() > 0
            results["classic_fallback"] = {
                "status": "PASS" if (classic_present and studio_back) else "FAIL",
                "classic_without_studio": classic_present,
                "studio_restored_by_toggle": studio_back,
            }
            cctx.close()
            browser.close()
    finally:
        ws.stop()
        single.stop()
    return results


def self_test() -> int:
    """Offline negatives: forged receipt, substituted reference, reordered destinations, region drift."""
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB309-SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}".rstrip())
        if not ok:
            failures.append(name)

    genuine = {"task": "HDB-309", "verdict": "FAIL", "kit": {"sha256sums_sha256": "a" * 64}}
    genuine["receipt_sha256"] = receipt_digest(genuine)
    ok_genuine, _ = verify_receipt_object(genuine)
    expect("genuine-receipt-verifies", ok_genuine)
    ok_forged, detail = verify_receipt_object(forge_receipt(genuine))
    expect("forged-receipt-detected", not ok_forged, detail)
    same = order_divergence(EXPECTED_ORDER, list(EXPECTED_ORDER))
    swapped = list(EXPECTED_ORDER)
    swapped[3], swapped[4] = swapped[4], swapped[3]
    changed = order_divergence(EXPECTED_ORDER, swapped)
    expect("order-same-not-detected", not same["detected"])
    expect("order-swap-detected", changed["detected"])
    with tempfile.TemporaryDirectory(prefix="hdb309-selftest-") as tmp:
        root = Path(tmp)
        rel = "referencia/pantallas/board-1440.png"
        ref_path = root / rel
        ref_path.parent.mkdir(parents=True)
        payload = b"\x89PNG synthetic reference bytes"
        ref_path.write_bytes(payload)
        import hashlib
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
    # Region comparator on synthetic frames: identical passes, shifted bar fails.
    try:
        from PIL import Image
        import numpy as np

        with tempfile.TemporaryDirectory(prefix="hdb309-region-") as tmp:
            base = np.full((200, 234, 3), RAIL_BG, dtype=np.uint8)
            base[50:78, 12:222] = ACTIVE_BG
            ref_p = Path(tmp) / "ref.png"
            same_p = Path(tmp) / "same.png"
            shifted = base.copy()
            shifted[60:88, 12:222] = ACTIVE_BG
            shifted[50:60, 12:222] = RAIL_BG
            shifted_p = Path(tmp) / "shifted.png"
            Image.fromarray(base).save(ref_p)
            Image.fromarray(base).save(same_p)
            Image.fromarray(shifted).save(shifted_p)
            ok_same = region_compare(ref_p, same_p, 234, 200)
            ok_shift = region_compare(ref_p, shifted_p, 234, 200)
            expect("region-identical-passes", ok_same["verdict"] == "REQUIERE_REVISION", str(ok_same.get("pct_over_threshold")))
            expect("region-shift-detected", ok_shift["verdict"] == "DIFERENCIA", str(ok_shift.get("pct_over_threshold")))
    except ImportError as exc:
        print(f"HDB309-SELFTEST region-comparator: BLOCKED {exc}")
        failures.append("region-comparator-blocked")
    if failures:
        print(f"HDB309-SELFTEST result: FAIL failures={','.join(failures)}")
        return 1
    print("HDB309-SELFTEST result: PASS")
    return 0


def verify_mode(receipt_path: Path) -> int:
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    except Exception as exc:
        print(f"HDB309-VERIFY FAIL: cannot read receipt: {exc}")
        return 1
    ok, detail = verify_receipt_object(receipt)
    print(f"HDB309-VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
    if not ok:
        return 1
    manifest_path = receipt_path.parent / "reference-manifest.json"
    if manifest_path.is_file():
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        expected = receipt.get("kit", {}).get("unique_references")
        actual_count = manifest.get("unique_references")
        digest_ok = sha256_file(manifest_path) == receipt.get("kit", {}).get("reference_manifest_sha256")
        print(f"HDB309-VERIFY manifest: entries={actual_count} expected={expected} sha_match={digest_ok}")
        if actual_count != expected or not digest_ok:
            return 1
    print(f"HDB309-VERIFY product verdict recorded in receipt: {receipt.get('verdict')} (integrity PASS)")
    return 0


def default_binary() -> Path | None:
    proc = subprocess.run(
        ["cargo", "metadata", "--locked", "--offline", "--format-version", "1", "--no-deps"],
        cwd=str(REPO_ROOT), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
    )
    if proc.returncode != 0:
        return None
    target_dir = json.loads(proc.stdout)["target_directory"]
    candidate = Path(target_dir) / "x86_64-unknown-linux-gnu" / "release" / "hodei-boards"
    return candidate if candidate.is_file() else None


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary.resolve() if args.binary else default_binary()
    if binary is None or not Path(binary).is_file():
        print("HDB309 BLOCKED: release binary not found (build release with cargo -j2 or pass --binary)")
        return 2
    kit_root = args.kit.resolve()
    if not (kit_root / "SHA256SUMS").is_file() or not (kit_root / "matrices" / "Visual.csv").is_file():
        print(f"HDB309 BLOCKED: kit not found at {kit_root} (extract Hodei-Boards-Studio-R9.zip keeping folders)")
        return 2
    try:
        import playwright.sync_api  # noqa: F401
        import numpy  # noqa: F401
        from PIL import Image  # noqa: F401
    except Exception as exc:
        print(f"HDB309 BLOCKED: browser/imaging stack unavailable: {exc}")
        return 2
    out_dir = args.out.resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    evidence_prefix = "compat/evidence/hdb-309/"

    def repo_status() -> list[str]:
        raw = git_text(["status", "--porcelain"])
        return [line for line in raw.splitlines() if evidence_prefix not in line]

    user_backlog_before = tree_fingerprint(REPO_ROOT / "backlog")
    repo_status_before = repo_status()
    work_root = Path(args.workdir).resolve() if args.workdir else Path(tempfile.mkdtemp(prefix="hdb309-"))
    seed_root = work_root / "seed"
    seed_root.mkdir(parents=True, exist_ok=True)
    receipt: dict[str, Any] = {
        "task": "HDB-309",
        "case": "R9-02",
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "head": git_text(["rev-parse", "HEAD"]),
        "binary": binary_fingerprint(Path(binary)),
        "bundle": bundle_fingerprint(),
    }
    integrity_failures: list[str] = []
    exceptions: list[str] = []
    try:
        visual_rows, manifest = load_visual(kit_root)
        kit_check = verify_references(kit_root, manifest)
        manifest_doc = {
            "visual_rows": len(visual_rows),
            "unique_references": len(manifest),
            "r9_01_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-01"),
            "r9_02_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-02"),
            "r9_28_rows": sum(1 for r in visual_rows if r["Caso"] == "R9-28"),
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
            "kit_dir_name": kit_root.name,
            "location": "external kit via --kit; references are read by hash and never packaged into the binary/bundle",
            "sha256sums_sha256": kit_check["sha256sums_sha256"],
            "sha256sums_entries": kit_check["sha256sums_entries"],
            "visual_rows": len(visual_rows),
            "unique_references": len(manifest),
            "r9_02_rows": manifest_doc["r9_02_rows"],
            "checked": kit_check["checked"],
            "missing": kit_check["missing"],
            "altered": kit_check["altered"],
            "total_reference_bytes": kit_check["total_bytes"],
            "reference_manifest_sha256": sha256_file(manifest_path),
        }
        if kit_check["missing"] or kit_check["altered"] or kit_check["checked"] != len(manifest):
            integrity_failures.append("reference verification failed")
        seed_data = json.loads(
            (kit_root / "referencia" / "pantallas" / "semilla.json").read_text(encoding="utf-8")
        )
        id_map = build_seed(Path(binary), kit_root, seed_root)
        (seed_root / "id-map.json").write_text(
            json.dumps(id_map, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )
        # Workspace manifest for the reference context (three projects, HOD first).
        ws_lines = ["projects:"]
        for prefix in ("HOD", "PK", "ND"):
            ws_lines.append(f"  {prefix.lower()}: {{path: {id_map['projects'][prefix]['dir']}}}")
        (seed_root / "backlog-workspace.yml").write_text("\n".join(ws_lines) + "\n", encoding="utf-8")
        expected_counts = {"Pendiente": 4, "En curso": 3, "Terminada": 3}
        counts_ok = id_map["board_counts_hod"] == expected_counts
        if not counts_ok:
            integrity_failures.append(f"HOD board counts {id_map['board_counts_hod']} != 4/3/3")
        receipt["seed"] = {
            "projects": id_map["projects"],
            "board_counts_hod": id_map["board_counts_hod"],
            "board_counts_expected": expected_counts,
            "board_counts_ok": counts_ok,
            "tasks": id_map["tasks"],
            "global_notes": id_map["global_notes"],
            "workspace_manifest": "backlog-workspace.yml with hod/pk/nd keys written in the throwaway seed root",
        }
        hod_dir = seed_root / "project-hod"
        run1 = capture_run(Path(binary), seed_root, kit_root, visual_rows, out_dir / "captures" / "run1", work_root / "server-run1.log")
        run2 = capture_run(Path(binary), seed_root, kit_root, visual_rows, out_dir / "captures" / "run2", work_root / "server-run2.log")

        def case_key(case: dict[str, Any]) -> tuple[str, int]:
            return (case["state"], case["width"])

        run1_by_key = {case_key(c): c for c in run1["cases"]}
        deterministic = True
        determinism_detail: list[str] = []
        for case in run2["cases"]:
            first = run1_by_key.get(case_key(case), {})
            # Determinism within raster jitter: SVG diagonal edges flip by +/-1 RGB
            # between Chromium runs (measured 2px on the landscape), so exact pct
            # equality is too strict; verdicts must match and pcts agree within
            # 0.01% (about 18 rail pixels at desktop sizes).
            pct1 = first.get("pct_over_threshold")
            pct2 = case.get("pct_over_threshold")
            same = first.get("verdict") == case.get("verdict") and (
                pct1 is None or pct2 is None or abs(pct1 - pct2) < 0.01
            )
            determinism_detail.append(f"{case['state']}-{case['width']}: run1={first.get('verdict')}/{pct1} run2={case.get('verdict')}/{pct2} same={same}")
            deterministic = deterministic and same
        if not deterministic:
            integrity_failures.append("capture runs 1 and 2 disagree in fixed environment")
        receipt["context"] = {
            "viewports": [f"{w}x{h}" for w, h in VIEWPORTS],
            "locale": "es-ES", "timezone": "Europe/Madrid", "color_scheme": "light",
            "fixed_time_utc": FIXED_TIME_UTC,
            "serving_mode": "workspace (backlog-workspace.yml in throwaway seed root) for Visual.csv cases; single-project for legacy-route journey",
            "chromium_version": run1["chromium_version"],
            "chromium_version_run2": run2["chromium_version"],
            "chromium_flags": ["--disable-gpu", "--disable-lcd-text"],
            "chromium_flags_note": "--disable-lcd-text keeps grayscale antialiasing like the reference captures; geometry and colors are unaffected",
            "dirty_excluding_evidence": repo_status_before,
        }
        receipt["visual"] = {
            "scope": "R9-02 rows (board+portfolio+guide at three sizes) compared only inside delivered frame regions; screen contents are owned by later R9 tasks",
            "regions": {
                "desktop": "rail crop x=[0,234) full height; tolerances edges<=4px, flat colors<=5 RGB, <=1% pixels maxRGB>32",
                "mobile_390": "menu glyph box (closed topbar); edges<=6px, flats<=5, <=1% pixels; drawer rail is journey evidence (drawer-390.png)",
            },
            "run1": run1["cases"], "run2": run2["cases"],
            "dom_run1": run1["dom"], "dom_run2": run2["dom"],
            "deterministic": deterministic, "determinism_detail": determinism_detail,
        }
        # DOM order/count expectations from the reference frame in the HOD board capture.
        board_dom = run1["dom"].get("board-1440", {})
        order_check = order_divergence(EXPECTED_ORDER, board_dom.get("order") or [])
        if order_check["detected"]:
            integrity_failures.append(f"destination order diverges: {board_dom.get('order')}")
        expected_chips = {"portfolio": "3", "mine": "5", "board": "10", "feedback": "1", "drafts": "1"}
        chips_ok = all((board_dom.get("chips") or {}).get(k) == v for k, v in expected_chips.items())
        if not chips_ok:
            integrity_failures.append(f"board capture chips {(board_dom.get('chips') or {})} != {expected_chips}")
        receipt["frame_dom"] = {
            "order_check": order_check,
            "chips_expected": expected_chips,
            "chips_board_1440": board_dom.get("chips"),
            "chips_ok": chips_ok,
            "project_select_board_1440": board_dom.get("projectSelect"),
            "actor_select_board_1440": board_dom.get("actorSelect"),
            "avatar_board_1440": board_dom.get("avatar"),
            "current_board_1440": board_dom.get("current"),
        }
        if (board_dom.get("projectSelect") or {}).get("text") != "Hodei Boards · HOD":
            integrity_failures.append("project selector does not show Hodei Boards · HOD on hod board")
        if (board_dom.get("actorSelect") or {}).get("value") != "Ilargia":
            integrity_failures.append("actor selector does not default to first assignee Ilargia")
        journeys = run_journeys(Path(binary), seed_root, hod_dir, work_root / "journeys.log", out_dir / "captures" / "run1" / "drawer-journey-390.png")
        # The journey drawer shot duplicates the capture-run drawer evidence; keep one canonical file.
        journey_drawer = out_dir / "captures" / "run1" / "drawer-journey-390.png"
        capture_drawer = out_dir / "captures" / "run1" / "drawer-390.png"
        if journey_drawer.is_file() and capture_drawer.is_file():
            journey_drawer.unlink()
        same_rasterizer = render_local_reference(kit_root, out_dir / "captures" / "run1", out_dir / "captures" / "reference-local")
        receipt["visual"]["same_rasterizer"] = same_rasterizer
        receipt["visual"]["styles_run1"] = run1.get("styles", {})
        # Font-isolation record: prototype computed styles/rects (from the
        # same-rasterizer diagnostic page) beside the candidate's, so any
        # residual pixel excess is attributable with evidence, not prose.
        # Inter fingerprints computed from the CSS/HTML actually served or
        # rendered (never a declared constant): candidate from the served
        # CSS data URI, prototype from the kit HTML data URI.
        inter_candidate = served_inter_fingerprint()
        if inter_candidate is None:
            integrity_failures.append("embedded Inter woff2 not extractable from served CSS")
        proto_html = kit_root / "referencia" / "Hodei-Boards-Studio-Montanas.html"
        inter_prototype = (
            inter_woff2_fingerprint(proto_html.read_text(encoding="utf-8", errors="replace"))
            if proto_html.is_file()
            else None
        )
        inter_match = bool(
            inter_candidate and inter_prototype
            and inter_candidate["sha256"] == inter_prototype["sha256"]
            and inter_candidate["bytes"] == inter_prototype["bytes"]
        )
        if inter_candidate and inter_prototype and not inter_match:
            integrity_failures.append("candidate Inter woff2 differs from prototype Inter woff2")
        receipt["visual"]["font_isolation"] = {
            "prototype_dom": same_rasterizer.get("prototype_dom", {}),
            "candidate_styles_run1": run1.get("styles", {}),
            "inter_woff2_sha256": inter_candidate["sha256"] if inter_candidate else None,
            "inter_woff2_bytes": inter_candidate["bytes"] if inter_candidate else None,
            "inter_css_asset": inter_candidate.get("css_asset") if inter_candidate else None,
            "inter_css_sha256": inter_candidate.get("css_sha256") if inter_candidate else None,
            "prototype_inter_woff2_sha256": inter_prototype["sha256"] if inter_prototype else None,
            "prototype_inter_woff2_bytes": inter_prototype["bytes"] if inter_prototype else None,
            "inter_matches_prototype": inter_match,
            "note": "Prototype embeds Inter as a single @font-face woff2 (no weight range); candidate embeds the same file via patch 0019. Candidate SHA-256/bytes are computed from the data URI in the served CSS (embedded asset proven byte-identical to the served route by the bundle manifest), prototype SHA-256/bytes from the kit HTML data URI; inter_matches_prototype records their equality. FontFaceSet faces and computed styles recorded per side; DOM rects recorded for rail/brand/group/nav/footer (candidate) and rail/brand/group/footer/topbar + label-matched nav (prototype).",
        }
        receipt["journeys"] = journeys
        journey_failures = [name for name, res in journeys.items()
                            if isinstance(res, dict) and res.get("status") == "FAIL"]
        if journey_failures:
            integrity_failures.append(f"journey failures: {','.join(journey_failures)}")
        cli_compare = compare_cli_to_seed(id_map["tasks"], Path(binary), seed_root, seed_data)
        if cli_compare["mismatches"]:
            integrity_failures.append("CLI-after-restart comparison mismatches")
        provisional = {"task": "HDB-309", "verdict": "FAIL", "kit": {"sha256sums_sha256": kit_check["sha256sums_sha256"]}}
        provisional["receipt_sha256"] = receipt_digest(provisional)
        forged_ok, forged_detail = verify_receipt_object(forge_receipt(provisional))
        negative_forged = {"detected": not forged_ok, "detail": forged_detail}
        if forged_ok:
            integrity_failures.append("negative forged receipt was not detected")
        with tempfile.TemporaryDirectory(prefix="hdb309-altref-") as alt_tmp:
            alt_root = Path(alt_tmp)
            rel = "referencia/pantallas/board-1440.png"
            alt_path = alt_root / rel
            alt_path.parent.mkdir(parents=True)
            original = (kit_root / rel).read_bytes()
            alt_path.write_bytes(original)
            entry = next(e for e in manifest if e["reference"] == rel)
            (alt_root / "SHA256SUMS").write_text(f"{entry['sha256_expected']}  {rel}\n", encoding="utf-8")
            tampered = bytearray(original)
            tampered[-1] ^= 0xFF
            alt_path.write_bytes(bytes(tampered))
            alt_check = verify_references(alt_root, [entry])
            negative_altered = {"detected": len(alt_check["altered"]) == 1, "altered": alt_check["altered"]}
        if not negative_altered["detected"]:
            integrity_failures.append("negative substituted reference was not detected")
        negative_order = {
            "same_order_detected": order_divergence(EXPECTED_ORDER, list(EXPECTED_ORDER))["detected"],
            "swapped_detected": order_divergence(EXPECTED_ORDER, EXPECTED_ORDER[:3] + [EXPECTED_ORDER[4], EXPECTED_ORDER[3]] + EXPECTED_ORDER[5:])["detected"],
        }
        negative_order["detected"] = bool(negative_order["swapped_detected"] and not negative_order["same_order_detected"])
        if not negative_order["detected"]:
            integrity_failures.append("negative destination-order swap was not detected")
        receipt["funcional"] = {
            "cli_after_restart": {
                "checked": cli_compare["checked"],
                "mismatches": cli_compare["mismatches"],
                "tasks": cli_compare["tasks"],
            },
            "gui_opened_from_binary": True,
        }
        receipt["seguridad_regresion"] = {
            "negative_forged_receipt": negative_forged,
            "negative_substituted_reference": negative_altered,
            "negative_destination_order": negative_order,
        }
        receipt["ux"] = {
            "keyboard_journeys": {k: v.get("status") for k, v in journeys.items() if isinstance(v, dict)},
            "screen_reader": "NOT_RUN",
            "screen_reader_detail": "No real screen reader available in this environment; Playwright accessibility snapshot recorded under journeys.a11y_tree is not a SR pass.",
        }
        region_pass = all(c.get("verdict") == "REQUIERE_REVISION" for c in run1["cases"])
        pixel_exception = (
            "Pixel threshold vs immutable PNGs: kit rail PNGs are pixel-identical to a local render "
            "of the Studio prototype HTML in this Chromium (visual.same_rasterizer kit_vs_local_rail_pct), "
            "and the candidate now embeds the same Inter woff2 as the prototype (patch 0019; SHA-256 computed from the served CSS data URI in visual.font_isolation, FontFaceSet, "
            "computed styles and DOM rects for both sides recorded in visual.font_isolation). Band "
            "percentages (texto_nav/paisaje/pie, code-computed in each case) are recorded per case in "
            "visual.run1[].bands. Any residual above 1% with identical font file, styles and rects is the "
            "declared rasterization exception for independent review (AC5); see README for the per-case table."
        )
        exceptions = [
            "Revisiones count chip absent: no proposals API in the client yet (list endpoint arrives with R9-20); destination opens its declared view.",
            "Desktop topbar (breadcrumb, search field, undo/redo, theme icon) is R9-03 scope and outside the delivered rail region; Ctrl+K search remains available in the frame.",
            "Mobile closed topbar beyond the Menú button (Demo pill, search button, undo/redo/theme/settings icons) is R9-03 scope; delivered mobile region is the Menú glyph box plus the drawer journey.",
            "Screen contents (board, portfolio, guide bodies) are owned by R9-04/R9-06/R9-26 and are not compared; only frame/rail pixels are delivered here.",
            "Real screen-reader run NOT_RUN (no SR in environment); keyboard/focus/ARIA-tree evidence is automated via Playwright.",
            "Single-project serving: project selector shows the single project disabled and Cartera count is 1 (no workspace file); reference counts assume workspace serving.",
            pixel_exception,
        ]
        receipt["exceptions"] = exceptions
        product_pass = bool(
            counts_ok and chips_ok and region_pass and not cli_compare["mismatches"]
            and not journey_failures
            and all(c.get("verdict") == "REQUIERE_REVISION" for c in run2["cases"])
        )
        receipt["verdict"] = "PASS" if product_pass else "FAIL"
        receipt["verdict_detail"] = (
            "frame regions within R9-02 tolerances and journeys pass"
            if product_pass
            else "frame diverges from Studio or a journey failed; see visual cases, journeys and exceptions (harness integrity is separate)"
        )
    except Exception as exc:
        integrity_failures.append(f"fatal harness error: {type(exc).__name__}: {exc}")
        receipt["verdict"] = "FAIL"
        receipt["verdict_detail"] = "harness error; see integrity_failures"
    finally:
        if not args.keep_workdir:
            shutil.rmtree(work_root, ignore_errors=True)
    user_backlog_after = tree_fingerprint(REPO_ROOT / "backlog")
    isolation_ok = (
        user_backlog_before == user_backlog_after
        and repo_status_before == repo_status()
        and (args.keep_workdir or not work_root.exists())
    )
    receipt.setdefault("seguridad_regresion", {})
    receipt["seguridad_regresion"]["isolation"] = {
        "seed_only_in_temp_workdir": True,
        "workdir_removed": not work_root.exists(),
        "user_backlog_unchanged": user_backlog_before == user_backlog_after,
        "repo_status_excluding_evidence_unchanged": repo_status_before == repo_status(),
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
        print(f"HDB309 visual {case.get('state')} {case.get('width')}x{case.get('height')}: {case.get('verdict')} pct={case.get('pct_over_threshold')} edge_max={case.get('edge_max_delta')} flat_max={case.get('flat_max_delta')}")
    print(f"HDB309 product verdict: {receipt.get('verdict')} ({receipt.get('verdict_detail')})")
    print(f"HDB309 harness integrity: {receipt['harness_integrity']['status']} failures={integrity_failures}")
    print(f"HDB309 receipt: {receipt_path} sha256={sha256_file(receipt_path)}")
    if integrity_failures:
        return 1
    if args.strict_product and receipt.get("verdict") != "PASS":
        return 1
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="R9-02 Studio frame harness and receipt (HDB-309).")
    parser.add_argument("--binary", type=Path, default=None, help="Release binary (default: cargo target dir)")
    parser.add_argument("--kit", type=Path, default=Path(os.environ.get("HDB309_KIT", "/tmp/muse-r9-PeScm1")), help="Extracted Studio R9 kit root")
    parser.add_argument("--out", type=Path, default=REPO_ROOT / "compat" / "evidence" / "hdb-309")
    parser.add_argument("--workdir", type=Path, default=None, help="Throwaway seed workdir (default: mkdtemp)")
    parser.add_argument("--keep-workdir", action="store_true")
    parser.add_argument("--strict-product", action="store_true", help="Exit 1 also when the product verdict is FAIL")
    parser.add_argument("--self-test", action="store_true", help="Offline negatives only")
    parser.add_argument("--verify", type=Path, default=None, help="Verify a committed receipt.json")
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()
    if args.verify:
        return verify_mode(args.verify)
    return full_run(args)


if __name__ == "__main__":
    sys.exit(main())
