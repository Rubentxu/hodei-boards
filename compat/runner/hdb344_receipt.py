#!/usr/bin/env python3
"""Global acceptance gate harness for the complete Studio lot (HDB-344).

HDB-344 re-runs the HDB-335 R9-28 control over the corrected bundle-163
artifact (base 9048c10d: patches 0162 veil + 0163 topbar). This runner is a
file copy/adaptation of hdb335_receipt.py with its hardened assertions
intact (expected_cases==138, five negatives, not_run_parity_blocks_pass,
failing_cases==recomputed, tampering caught in both modes); the HDB-335
runner and evidence stay untouched as historical record.

R9-28 ("Bloquear la aceptacion global si falla el recorrido real")
integrates the verification as a PipelineK control: it compares the
138 complete kit references of the lot on ONE Rust artifact (the kit
``Visual.csv`` R9-28 rows, references verified by SHA against
``SHA256SUMS`` and never regenerated from the candidate), exercises
the real two-agent-plus-person cycle (create, reserve, propose,
review, document, reopen after a server restart) correlating
project, task id, revision and receipts across GUI, CLI, SDK (HTTP
API and BoardsClient), MCP capability discovery, WebMCP and Code
Mode probes according to each surface's served contract, and proves
the control FAILS on the five mandated negatives (another GUI with
the same API, disconnected button, acknowledgement without
persistence, duplicate, absent agent).

The global verdict is computed from the receipts, never painted:
PASS only when every one of the 138 region budgets holds (fresh
pixels <= 1% over RGB 32 in the delivered region, inherited edges
<= 4 px desktop / 6 px mobile, inherited flat colours within
+/-5 RGB), the cycle correlates on every required surface, every
negative is caught, and no parity item stands at NOT_RUN. Known
lot deviations (HDB-329 execution 1280/390, HDB-331 console, the
HDB-334 transversal table) are recomputed fresh here and stand as
measured; a FAIL blocks global acceptance by construction.

Format v2 (HDB-347): ``evaluate_global`` is the single verdict
derivation over exact inventories with multiplicity, closed state
enums, limits recomputed from finite raw measurements, and evidence
linked to binary and seed. Absent is NOT_RUN, malformed is INVALID
and over-budget is FAIL; a FAIL is never converted to PASS. Legacy
v1 receipts (no ``format_version``) stay readable but are never
eligible for promotion.

Versioned evaluator and split collection/promotion (HDB-355):
``evaluate_global(receipt, evaluator_version=...)`` and the
``--evaluator-version`` CLI flag select the required receipt format
explicitly; the default stays the current writing version (2), so
historical receipts evaluate exactly as before and promotion
rejection is conserved under every supported version. Version 3 is
admitted as the next evaluator (same derivation until its own deltas
land); an unsupported version is INVALID, never PASS. Collection
(``--verify``) and promotion (``--assert-pass``) are separate modes:
an honest red receipt verifies with exit 0 so change-test results
remain obtainable, while ``--assert-pass`` -- run as the final
pipeline stage -- still blocks the lane on any non-PASS verdict.
The pristine seed is reused through the fingerprint cache in
``hdb308_seed.ensure_seed_cache`` (binary + seed bytes) and copied
per run; alignments mutate only the run copy.

Exit-code contract (no false successes):

- ``0`` -- harness integrity holds (kit references verify, seed/CLI
  agrees, every planned check executed and recorded, isolation
  holds). Product verdicts live in the receipt.
- ``1`` -- harness integrity failure (including malformed/repainted
  evidence in ``--verify``/``--assert-pass``: structural assertions on
  ``expected_cases``, the five negatives, the NOT_RUN flag and
  ``failing_cases`` violated, reported as MALFORMED-REPAINTED, distinct
  from an ordinary product FAIL), or ``--assert-pass`` when the
  computed global verdict is not PASS (acceptance blocked).
- ``2`` -- BLOCKED: binary, kit, browser or imaging stack
  unavailable, or a runner prerequisite missing.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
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
from hdb308_seed import copy_seed_cache, ensure_seed_cache  # noqa: E402
from hdb309_receipt import WsServer, free_port  # noqa: E402,F401
from hdb322_receipt import _seed_library_folders  # noqa: E402
from hdb326_receipt import _seed_adr_body  # noqa: E402
from hdb333_receipt import _align_dependencies, _align_placeholders  # noqa: E402
from hdb334_receipt import (  # noqa: E402
    ROUTE_URL,
    _open_detalle_mouse,
    _seed_review_preview334,
    _sidecar_bytes334,
    _restore_sidecar334,
    edge_tolerance,
    pixel_compare334,
    region_box,
)

PIXEL_THRESHOLD_RGB = 32
MAX_PCT_OVER = 1.0
FLAT_TOLERANCE = 5
EXPECTED_CASES = 138
NEGATIVE_KEYS = (
    "otra_gui_mismo_api", "boton_desconectado", "acuse_sin_persistencia",
    "duplicado", "agente_ausente",
)
MALFORMED_LABEL = "MALFORMED-REPAINTED EVIDENCE"

# Receipt format v2 (HDB-347): exact inventories with multiplicity, closed
# state enums and blocker kinds (absent = NOT_RUN, malformed = INVALID,
# over-budget = FAIL). Legacy v1 receipts (no format_version) stay readable
# but are never eligible for promotion.
RECEIPT_FORMAT_VERSION = 2
# Evaluator versions admitted by evaluate_global (HDB-355): the default
# is the current writing version (2); 3 is the next evaluator, admitted
# with the same derivation until its own deltas land. Any other version
# is INVALID (unsupported), never a silent fallback to current rules.
SUPPORTED_EVALUATOR_VERSIONS = frozenset({2, 3})
CASE_WIDTHS = (1440, 1280, 390)
CASE_VERDICTS = frozenset({"REQUIERE_REVISION", "DIFERENCIA", "NOT_RUN"})
STEP_RESULTS = frozenset({"PASS", "FAIL", "NOT_RUN"})
PARITY_STATES = frozenset({"EXECUTED", "NOT_RUN", "FAIL"})
CYCLE_STEPS = (
    "crear-agenteA-cli", "reservar-agenteB-api", "proponer-agenteA-cli",
    "revisar-persona-gui", "documentar-agenteB-gui", "sdk-releer-task-view",
    "reabrir-tras-reinicio",
)
SURFACE_KEYS = (
    "gui", "cli", "sdk_api", "sdk_boardsclient",
    "mcp_discover", "code_mode", "webmcp_probe",
)
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")

# Owning task per matrix state (edge/flat inheritance, deviation routing).
STATE_OWNER = {
    "adr": 326, "agents": 324, "archive": 330, "board": 311, "buscar": 310,
    "detalle": 314, "docs": 322, "drafts": 330, "execution": 329,
    "feedback": 319, "flujo": 318, "guide": 333, "library": 321,
    "mine": 324, "plan": 323, "portfolio": 313, "recipes": 332,
    "review": 328, "settings": 315, "stats": 325, "sync": 316,
    "alta": 313, "multi": 313, "lista": 311, "filtros": 312, "lote": 312,
    "vistas": 312, "nueva": 314, "compacto": 315, "diagnostico": 315,
    "oscuro": 315, "entrega": 316, "sesion": 316, "ejecucion": 317,
    "relaciones": 318, "conversacion": 319, "responder": 319,
    "expediente": 320, "importar": 321, "editar": 322, "asignar": 323,
    "sustituir": 326, "api": 327, "catalogo": 327, "consola": 331,
    "simular": 332,
}
# Receipt state spelling when it differs from the matrix Estado.
RECEIPT_STATE_ALIAS = {"consola": "console"}
STATES46 = sorted(STATE_OWNER)

NOT_RUN = [
    {
        "item": "WebMCP en navegador real (correlacion GUI-WebMCP)",
        "cause": "El Chromium headless del arnes no expone un canal WebMCP conducido: la superficie se sondea en pagina (navigator.modelContext) y se declara NOT_RUN con causa, igual que en HDB-288/298/305/316. NOT_RUN no suma como paridad.",
        "substitute": "Sonda DOM en el recorrido real (presencia/ausencia de modelContext) registrada en surfaces.webmcp_probe; ninguna afirmacion de paridad WebMCP se deriva de ella.",
    },
    {
        "item": "Ejecucion de recetas Code Mode desde la consola",
        "cause": "El servidor local no compone el servicio hospedado ni el trabajador de equipo (declarado en HDB-331): la disponibilidad del ejecutor se prueba con la sonda real GET /api/code-mode/environment y el ping de code-mode-worker, sin ejecutar ninguna receta y sin sustituirla por ejecucion local.",
        "substitute": "Sonda de entorno y ping registrados en surfaces.code_mode; la correlacion de recetas queda NOT_RUN y bloquea el PASS global.",
    },
    {
        "item": "Lector de pantalla real (recorrido hablado)",
        "cause": "Sin canal de captura de voz en el arnes headless (misma causa declarada en HDB-334): Orca puede estar instalado pero no se conduce sobre Chromium headless ni se capturan sus enunciados.",
        "substitute": "Roles, nombres accesibles y regiones live ejercitados por DOM en los recorridos GUI; sin afirmacion de paridad de lector de pantalla.",
    },
    {
        "item": "Navegador real de la persona fuera de Chromium headless",
        "cause": "Solo se ejercita el Chromium headless de Playwright del arnes; no se afirma Safari, Firefox ni el navegador instalado.",
        "substitute": "Recorridos reales de raton/teclado en Chromium headless sobre el mismo artefacto del lote de 138.",
    },
    {
        "item": "MCP como servidor de herramientas en vivo",
        "cause": "Segun el contrato servido, la superficie ejecutable en este arnes es el descubrimiento de capacidades (capabilities discover) y la correlacion CLI/SDK; no se levanta un servidor MCP externo contra el candidato.",
        "substitute": "Descubrimiento MCP registrado en surfaces.mcp_discover (operaciones declaradas); la ejecucion MCP extremo a extremo queda NOT_RUN y no suma como paridad.",
    },
]

MARKER_TITLE = "Tarea transversal HDB344 dos agentes"
REVISED_TITLE = "Titulo revisado HDB344 tras revision"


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


def inherited_edge_flat335(state: str, width: int) -> dict[str, Any]:
    """Edge/flat maxima persisted by the owning task receipt (declared).

    Read-only extraction from compat/evidence/hdb-<owner>/receipt.json;
    the values are inherited evidence, labelled as such per case. A
    missing value fails the case closed (found=False).
    """
    owner = STATE_OWNER[state]
    receipt_state = RECEIPT_STATE_ALIAS.get(state, state)
    path = REPO_ROOT / "compat" / "evidence" / f"hdb-{owner}" / "receipt.json"
    base = {"owner_task": f"HDB-{owner}", "source": str(path.relative_to(REPO_ROOT)),
            "edge_max_delta": None, "flat_max_delta": None, "found": False}
    if not path.is_file():
        return base
    try:
        receipt = json.loads(path.read_text(encoding="utf-8"))
    except Exception:
        return base
    best = None
    for cases in _iter_case_lists(receipt.get("visual")):
        for case in cases:
            if case.get("state") == receipt_state and int(case.get("width") or 0) == width:
                best = case
                break
        if best is not None:
            break
    if best is None:
        return base
    base.update({
        "found": True,
        "edge_max_delta": best.get("edge_max_delta"),
        "flat_max_delta": best.get("flat_max_delta"),
        "owner_verdict": best.get("verdict"),
    })
    return base


def _finite_number(value: Any) -> float | None:
    """Finite real number from a JSON value, or None (bool/str/NaN rejected)."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    number = float(value)
    return number if math.isfinite(number) else None


def case_budget_pass(case: dict[str, Any]) -> bool:
    """One region budget, recomputed from raw measurements.

    Fresh pixels: finite pct in [0, MAX_PCT_OVER]. Inherited edge/flat:
    finite raw deltas in [0, tolerance], with the edge tolerance derived
    from the width (a recorded tolerance that disagrees fails closed);
    the recorded pass flags must also hold. Painted flags never override
    a raw measurement out of budget (HDB-347).
    """
    if not isinstance(case, dict):
        return False
    if case.get("verdict") != "REQUIERE_REVISION":
        return False
    if case.get("pixel_verdict") != "REQUIERE_REVISION":
        return False
    pct = _finite_number(case.get("pct_over_threshold"))
    if pct is None or pct < 0 or pct > MAX_PCT_OVER:
        return False
    width = case.get("width")
    if isinstance(width, bool) or not isinstance(width, int):
        return False
    tolerance = edge_tolerance(width)
    recorded_tolerance = _finite_number(case.get("edge_tolerance_px"))
    if recorded_tolerance is not None and recorded_tolerance != tolerance:
        return False
    edge = _finite_number(case.get("edge_max_delta_inherited"))
    flat = _finite_number(case.get("flat_max_delta_inherited"))
    if edge is None or flat is None or edge < 0 or flat < 0:
        return False
    if edge > tolerance or flat > FLAT_TOLERANCE:
        return False
    return bool(case.get("inherited_found") is True
                and case.get("edge_pass_inherited") is True
                and case.get("flat_pass_inherited") is True)


def _case_measurement_invalid(case: dict[str, Any]) -> bool:
    """Present-but-impossible measurements (malformed, not merely over budget)."""
    for field in ("pct_over_threshold", "edge_max_delta_inherited",
                  "flat_max_delta_inherited"):
        if field in case:
            value = _finite_number(case.get(field))
            if value is None or value < 0:
                return True
    for field in ("verdict", "pixel_verdict"):
        value = case.get(field)
        if field in case and (not isinstance(value, str) or value not in CASE_VERDICTS):
            return True
    width = case.get("width")
    if (isinstance(width, int) and not isinstance(width, bool)
            and "edge_tolerance_px" in case):
        recorded = _finite_number(case.get("edge_tolerance_px"))
        if recorded is None or recorded != edge_tolerance(width):
            return True
    return False


def recomputed_failing_cases(cases: list[dict[str, Any]]) -> list[str]:
    failing: list[str] = []
    for case in cases:
        if not case_budget_pass(case):
            if isinstance(case, dict):
                failing.append(f"{case.get('state')}-{case.get('width')}")
            else:
                failing.append(f"unkeyed-{type(case).__name__}")
    return failing


def structural_errors(receipt: dict[str, Any]) -> list[str]:
    """Evidence-shape assertions a full field rewrite + rehash would break.

    These are not product verdicts: a violated assertion means the
    receipt body is malformed/repainted (expected-case count drifted,
    a mandated negative key deleted, the NOT_RUN parity rule switched
    off, or the recorded failing list disagrees with the cases), even
    when the self-hash over the rewritten body verifies again. An
    uncaught negative (``caught`` recorded as False) is deliberately
    not structural here: it is an ordinary FAIL via evaluate_global.
    """
    errors: list[str] = []
    visual = receipt.get("visual")
    if not isinstance(visual, dict):
        visual = {}
    raw_cases = visual.get("cases")
    cases = raw_cases if isinstance(raw_cases, list) else []
    expected = visual.get("expected_cases")
    if type(expected) is not int or expected != EXPECTED_CASES:
        errors.append(
            f"visual.expected_cases assertion violated: "
            f"expected_cases==138 required, got {expected!r}")
    negatives = receipt.get("negatives")
    if not isinstance(negatives, dict):
        errors.append(
            "negatives assertion violated: five negative keys present "
            f"required, got {type(negatives).__name__}")
    else:
        for name in NEGATIVE_KEYS:
            if name not in negatives:
                errors.append(
                    f"negatives.{name} assertion violated: five negative "
                    "keys present required, key missing")
            elif (not isinstance(negatives[name], dict)
                    or "caught" not in negatives[name]
                    or not isinstance(negatives[name].get("caught"), bool)):
                errors.append(
                    f"negatives.{name}.caught assertion violated: caught "
                    "verdict recorded (boolean) required for each negative")
    if receipt.get("not_run_parity_blocks_pass") is not True:
        errors.append(
            "not_run_parity_blocks_pass assertion violated: "
            f"not_run_parity_blocks_pass==True required, got "
            f"{receipt.get('not_run_parity_blocks_pass')!r}")
    recorded = visual.get("failing_cases")
    recomputed = recomputed_failing_cases(cases)
    if recorded != recomputed:
        first_diff = None
        if isinstance(recorded, list):
            for idx, pair in enumerate(zip(recorded, recomputed)):
                if pair[0] != pair[1]:
                    first_diff = idx
                    break
            else:
                first_diff = min(len(recorded), len(recomputed))
        errors.append(
            "visual.failing_cases assertion violated: "
            "failing_cases==recomputed-from-cases required, "
            f"recorded_len={len(recorded) if isinstance(recorded, list) else type(recorded).__name__} "
            f"recomputed_len={len(recomputed)} first_diff_index={first_diff}")
    return errors


def evaluate_global(
    receipt: dict[str, Any],
    evaluator_version: int | None = None,
) -> dict[str, Any]:
    """Compute the global verdict from validated measurements (never painted).

    The single verdict derivation (HDB-347), parametrized by evaluator
    version (HDB-355). Inventories are exact sets with multiplicity
    (cases, cycle steps, surfaces, negatives); limits are recomputed
    from raw measurements; evidence must link to the tested binary and
    seed. Each blocker carries a kind: absent evidence is NOT_RUN,
    malformed/ineligible evidence is INVALID, and a measured excess
    over budget is FAIL. ``verdict`` stays PASS/FAIL for existing
    consumers; ``classification`` refines a FAIL by its dominant kind
    (INVALID > NOT_RUN > FAIL). No blocker kind ever derives PASS.

    ``evaluator_version=None`` selects the current writing version
    (``RECEIPT_FORMAT_VERSION``), so historical receipts evaluate
    exactly as before. An explicit version requires receipts of
    exactly that format to be promotion-eligible; an unsupported
    version is INVALID. Promotion rejection is conserved: no version
    admits a FAIL, INVALID or NOT_RUN receipt as PASS.
    """
    required_version = (RECEIPT_FORMAT_VERSION if evaluator_version is None
                        else evaluator_version)
    details: list[dict[str, str]] = []

    def block(kind: str, message: str) -> None:
        details.append({"kind": kind, "message": message})

    if not isinstance(receipt, dict):
        block("INVALID", f"receipt: expected object, got {type(receipt).__name__}")
        return {"verdict": "FAIL", "classification": "INVALID",
                "evaluator_version": required_version,
                "blockers": [d["message"] for d in details],
                "blocker_details": details,
                "structural_errors": ["receipt is not an object"],
                "malformed": True}
    malformed = structural_errors(receipt)
    for err in malformed:
        block("INVALID", f"malformed: {err}")
    # Evaluator version: unsupported selections never fall back silently.
    if (isinstance(required_version, bool) or not isinstance(required_version, int)
            or required_version not in SUPPORTED_EVALUATOR_VERSIONS):
        block("INVALID",
              f"evaluator_version={required_version!r}: unsupported evaluator "
              f"version; supported={sorted(SUPPORTED_EVALUATOR_VERSIONS)}")
    # Format version: legacy/other-version receipts stay readable but
    # are never promotion-eligible under this evaluator version.
    fmt = receipt.get("format_version")
    if fmt != required_version or isinstance(fmt, bool):
        block("INVALID",
              f"format_version={fmt!r}: format {required_version} required "
              "for promotion under this evaluator version; receipt "
              "readable, not eligible")
    # Evidence linkage to the tested binary and the seed.
    binario = receipt.get("binario")
    if not isinstance(binario, dict):
        block("NOT_RUN", "binario: absent (evidence not linked to a tested binary)")
    else:
        sha = binario.get("sha256")
        if sha is None:
            block("NOT_RUN", "binario.sha256: absent (evidence not linked to a tested binary)")
        elif not isinstance(sha, str) or not SHA256_RE.match(sha):
            block("INVALID", f"binario.sha256: malformed fingerprint {str(sha)[:24]!r}")
        if "size_bytes" in binario:
            size = binario.get("size_bytes")
            if isinstance(size, bool) or not isinstance(size, int) or size <= 0:
                block("INVALID", f"binario.size_bytes: malformed {size!r}")
    seed = receipt.get("seed")
    if not isinstance(seed, dict):
        block("NOT_RUN", "seed: absent (evidence not linked to a seed)")
    else:
        for field in ("projects", "allocated"):
            value = seed.get(field)
            if value is None:
                block("NOT_RUN", f"seed.{field}: absent (evidence not linked to a seed)")
            elif not isinstance(value, dict) or not value:
                block("INVALID", f"seed.{field}: malformed (non-empty object required)")
    # Visual cases: exact multiset of states x widths, budgets recomputed.
    visual = receipt.get("visual")
    cases: list[Any] = []
    if not isinstance(visual, dict):
        block("INVALID", "visual: absent or not an object")
    elif not isinstance(visual.get("cases"), list):
        block("INVALID", "visual.cases: absent or not a list")
    else:
        cases = visual.get("cases") or []
        counts: Counter = Counter()
        unkeyed = 0
        for case in cases:
            if isinstance(case, dict) and isinstance(case.get("state"), str) \
                    and isinstance(case.get("width"), int) \
                    and not isinstance(case.get("width"), bool):
                counts[(case["state"], case["width"])] += 1
            else:
                unkeyed += 1
        expected_keys = {(s, w) for s in STATES46 for w in CASE_WIDTHS}
        missing = sorted(expected_keys - set(counts))
        if missing:
            block("NOT_RUN",
                  f"inventory: {len(missing)} of {EXPECTED_CASES} cases absent: {missing[:12]}")
        duplicates = sorted(k for k, n in counts.items() if n > 1)
        if duplicates:
            block("INVALID",
                  f"inventory: {len(duplicates)} cases duplicated: {duplicates[:12]}")
        extra = sorted(set(counts) - expected_keys)
        if extra or unkeyed:
            block("INVALID",
                  f"inventory: {len(extra) + unkeyed} cases outside the exact set: {extra[:12]}")
        invalid_cases = [f"{c.get('state')}-{c.get('width')}" for c in cases
                         if isinstance(c, dict) and _case_measurement_invalid(c)]
        if invalid_cases:
            block("INVALID",
                  f"visual: {len(invalid_cases)} cases with malformed measurements: {invalid_cases[:12]}")
    failing = recomputed_failing_cases([c for c in cases if isinstance(c, dict)])
    if failing:
        block("FAIL", f"visual: {len(failing)} region budgets fail: {failing[:12]}")
    # Two-agent cycle: exact step inventory, closed result enum.
    cycle = receipt.get("cycle")
    if not isinstance(cycle, dict):
        block("NOT_RUN", "cycle: absent (two-agent cycle not recorded)")
    else:
        result = cycle.get("result")
        if result is None:
            block("NOT_RUN", "cycle: result absent")
        elif not isinstance(result, str) or result not in STEP_RESULTS:
            block("INVALID", f"cycle: result={result!r} outside the closed enum")
        elif result != "PASS":
            block("NOT_RUN" if result == "NOT_RUN" else "FAIL",
                  f"cycle: result={result}")
        steps = cycle.get("steps")
        if not isinstance(steps, dict):
            block("NOT_RUN", "cycle.steps: absent (no step recorded)")
        else:
            absent_steps = [n for n in CYCLE_STEPS if n not in steps]
            if absent_steps:
                block("NOT_RUN", f"cycle.steps: {len(absent_steps)} steps absent: {absent_steps}")
            extra_steps = sorted(set(steps) - set(CYCLE_STEPS))
            if extra_steps:
                block("INVALID", f"cycle.steps: steps outside the exact set: {extra_steps}")
            for name in CYCLE_STEPS:
                entry = steps.get(name)
                if entry is None:
                    continue  # absence already blocked above
                if not isinstance(entry, dict):
                    block("INVALID", f"cycle/{name}: step not an object")
                    continue
                step_result = entry.get("result")
                if step_result is None:
                    block("NOT_RUN", f"cycle/{name}: result absent")
                elif not isinstance(step_result, str) or step_result not in STEP_RESULTS:
                    block("INVALID", f"cycle/{name}: result={step_result!r} outside the closed enum")
                elif step_result == "FAIL":
                    block("FAIL", f"cycle/{name}: result=FAIL")
                elif step_result == "NOT_RUN":
                    block("NOT_RUN", f"cycle/{name}: result=NOT_RUN")
    # Surfaces: exact channel inventory, closed parity enum.
    surfaces = receipt.get("surfaces")
    if not isinstance(surfaces, dict):
        block("NOT_RUN", "surfaces: absent (no channel recorded)")
    else:
        absent_surfaces = [n for n in SURFACE_KEYS if n not in surfaces]
        if absent_surfaces:
            block("NOT_RUN", f"surfaces: {len(absent_surfaces)} channels absent: {absent_surfaces}")
        extra_surfaces = sorted(set(surfaces) - set(SURFACE_KEYS))
        if extra_surfaces:
            block("INVALID", f"surfaces: channels outside the exact set: {extra_surfaces}")
        for name in SURFACE_KEYS:
            entry = surfaces.get(name)
            if entry is None:
                continue  # absence already blocked above
            if not isinstance(entry, dict):
                block("INVALID", f"surface/{name}: channel not an object")
                continue
            parity = entry.get("parity")
            if parity is None:
                block("NOT_RUN", f"surface/{name}: parity absent")
            elif not isinstance(parity, str) or parity not in PARITY_STATES:
                block("INVALID", f"surface/{name}: parity={parity!r} outside the closed enum")
            elif parity == "NOT_RUN":
                block("NOT_RUN", f"surface/{name}: NOT_RUN is not parity")
            elif parity == "FAIL":
                block("FAIL", f"surface/{name}: parity=FAIL")
    # Negatives: exact key set (structural checks cover gaps), each caught.
    negatives = receipt.get("negatives")
    if not isinstance(negatives, dict):
        block("INVALID", "negatives: absent or not an object")
    else:
        extra_negatives = sorted(set(negatives) - set(NEGATIVE_KEYS))
        if extra_negatives:
            block("INVALID", f"negatives: keys outside the exact set: {extra_negatives}")
        for name in NEGATIVE_KEYS:
            entry = negatives.get(name)
            if entry is not None and (not isinstance(entry, dict)
                                      or entry.get("caught") is not True):
                block("FAIL", f"negative/{name}: not caught by the control")
    # Declared NOT_RUN items never sum as parity.
    not_run = receipt.get("not_run")
    if not_run is not None and not isinstance(not_run, list):
        block("INVALID", "not_run: not a list")
    elif receipt.get("not_run_parity_blocks_pass", True) and not_run:
        block("NOT_RUN", f"not_run: {len(not_run)} items stand at NOT_RUN (not parity)")
    kinds = {d["kind"] for d in details}
    classification = ("PASS" if not details else
                      "INVALID" if "INVALID" in kinds else
                      "NOT_RUN" if "NOT_RUN" in kinds else "FAIL")
    return {"verdict": "PASS" if not details else "FAIL",
            "classification": classification,
            "evaluator_version": required_version,
            "blockers": [d["message"] for d in details],
            "blocker_details": details,
            "structural_errors": malformed, "malformed": bool(malformed)}


def _run_cli(binary: Path, cwd: Path, args: list[str],
             env_extra: dict[str, str] | None = None) -> tuple[int, str]:
    proc = subprocess.run(
        [str(binary), *args], cwd=str(cwd), stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, text=True, check=False, timeout=120,
        env={**os.environ, **(env_extra or {})},
    )
    return proc.returncode, (proc.stdout + proc.stderr)


def _cli_json(binary: Path, cwd: Path, args: list[str]) -> dict[str, Any]:
    code, out = _run_cli(binary, cwd, args)
    if code != 0:
        raise RuntimeError(f"CLI {args} rc={code}: {out.strip()[:300]}")
    return json.loads(out[out.index("{"):] if "{" in out else out)


def _api_call(server: WsServer, method: str, path: str,
              body: dict[str, Any] | None = None) -> tuple[int, dict[str, Any]]:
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


def _frontmatter335(path: Path) -> dict[str, Any]:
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
            result.setdefault(current_key, []).append(item.group(1).strip().strip("'\""))
            continue
        m = re.match(r"^([A-Za-z0-9_-]+):\s*(.*)$", line)
        if m:
            current_key = m.group(1)
            value = m.group(2).strip().strip("'\"")
            result[current_key] = value if value else []
    return result


def _open_detalle335(page: Any, allocated_id: str) -> None:
    _open_detalle_mouse(page, allocated_id)


def _prepare_state335(page: Any, server: WsServer, state: str,
                      allocated: dict[str, Any]) -> None:
    """Drive the candidate to a matrix state (owner openers, HDB-308..333)."""
    hod101 = str(allocated["HOD-101"])
    hod103 = str(allocated["HOD-103"])
    if state == "detalle":
        page.goto(server.address + "/projects/hod/board")
        page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
        page.wait_for_timeout(900)
        _open_detalle335(page, hod101)
        return
    if state == "buscar":
        page.goto(server.address + "/projects/hod/board")
        page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
        page.wait_for_timeout(900)
        page.keyboard.press("Control+k")
        page.wait_for_selector(".studio-search-panel", timeout=15000)
        page.wait_for_selector(".studio-search-hit", timeout=15000)
        page.wait_for_timeout(700)
        return
    if state == "flujo":
        page.goto(server.address + "/projects/hod/board")
        page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
        page.wait_for_timeout(900)
        page.locator('[data-testid="studio-layout-flow"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-flow-node-center"]', timeout=20000)
        page.wait_for_timeout(900)
        return
    if state == "lista":
        page.goto(server.address + "/projects/hod/board")
        page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
        page.wait_for_timeout(900)
        page.locator('[data-testid="studio-layout-list"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-task-row"]', timeout=30000)
        page.wait_for_timeout(900)
        return
    if state == "nueva":
        page.goto(server.address + "/projects/hod/board")
        page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
        page.wait_for_timeout(900)
        page.locator('[data-testid="task-create-open"]').first.click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
        page.wait_for_timeout(900)
        return
    if state in ("filtros", "vistas", "lote"):
        page.goto(server.address + "/projects/hod/board")
        page.wait_for_selector('[data-testid="studio-topbar"]', timeout=30000)
        page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
        page.wait_for_timeout(900)
        if state == "filtros":
            page.locator('[data-testid="task-filter-open"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-organize-filters-dialog"]', timeout=15000)
            page.wait_for_selector('[data-testid="studio-filter-text"]', timeout=15000)
        elif state == "vistas":
            page.locator('[data-testid="studio-views-open"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-organize-views-dialog"]', timeout=15000)
            page.wait_for_selector('[data-testid="studio-view-name"]', timeout=15000)
            try:
                page.wait_for_selector('[data-testid="studio-view-loading"]', state="detached", timeout=10000)
            except Exception:
                pass
        else:
            page.locator("button", has_text="Seleccionar visibles").first.click(timeout=10000)
            page.wait_for_function(
                "() => Array.from(document.querySelectorAll('button')).some(b => (b.textContent || '').includes('Acciones'))",
                timeout=15000)
        page.wait_for_timeout(800)
        return
    if state in ("conversacion", "ejecucion", "expediente", "relaciones"):
        page.goto(server.address + "/projects/hod/board")
        page.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
        page.wait_for_timeout(900)
        _open_detalle335(page, hod101)
        if state == "conversacion":
            page.locator('[data-testid="studio-tab-conversación"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-new-question"]', timeout=10000)
        elif state == "ejecucion":
            page.locator('[data-testid="studio-tab-ejecución"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-task-plan"]', timeout=10000)
        elif state == "expediente":
            page.locator('[data-testid="studio-tab-expediente"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-expediente-evidence-title"]', timeout=15000)
        else:
            page.locator('[data-testid="studio-tab-relaciones"]').click(timeout=10000)
            page.wait_for_selector('[data-testid^="studio-relation-dep-"]', state="attached", timeout=20000)
        page.wait_for_timeout(900)
        return
    if state in ("multi", "alta"):
        page.goto(server.address + "/")
        page.wait_for_selector('[data-testid="studio-portfolio-card"]', timeout=30000)
        page.wait_for_timeout(900)
        if state == "multi":
            page.locator('[data-testid="studio-joint-board-open"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-multi-task-card"]', timeout=30000)
        else:
            page.locator('[data-testid="studio-add-project-open"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-add-project-dialog"]', timeout=15000)
            page.wait_for_selector('[data-testid="studio-add-project-name"]', timeout=15000)
        page.wait_for_timeout(900)
        return
    if state in ("compacto", "diagnostico", "oscuro"):
        page.goto(server.address + "/projects/hod/settings")
        page.wait_for_selector('[data-testid="studio-settings"]', timeout=30000)
        page.wait_for_function(
            "() => ((document.querySelector('[data-testid=\"studio-settings-project-line\"]') || {}).textContent || '').includes('project-hod')",
            timeout=20000)
        if state == "diagnostico":
            page.locator('[data-testid="studio-settings-diagnose-open"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-settings-diagnose-summary"]', timeout=20000)
        elif state == "oscuro":
            page.locator('[data-testid="studio-settings-theme-toggle"]').hover(timeout=10000)
            page.wait_for_timeout(400)
        page.wait_for_timeout(900)
        return
    if state in ("entrega", "sesion"):
        page.goto(server.address + "/projects/hod/sync")
        page.wait_for_selector('[data-testid="studio-sync"]', timeout=30000)
        page.wait_for_timeout(900)
        if state == "entrega":
            page.locator('[data-testid="sync-review-open"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="sync-delivery-panel"]', timeout=20000)
            page.wait_for_function(
                "() => ((document.querySelector('[data-testid=\"sync-delivery-lanes\"]') || {}).textContent || '').includes('Git')",
                timeout=20000)
        else:
            page.locator('[data-testid="sync-worktree-open"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="sync-session-panel"]', timeout=20000)
            page.wait_for_function(
                "() => { const s = document.querySelector('[data-testid=\"sync-session-task\"]'); return !!s && s.options.length > 0; }",
                timeout=20000)
        page.wait_for_timeout(900)
        return
    if state == "importar":
        page.goto(server.address + "/projects/hod/library")
        page.wait_for_selector('[data-testid="studio-library-summary"]', timeout=30000)
        page.wait_for_timeout(900)
        page.locator('[data-testid="studio-library-import-open"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-library-import-dialog"]', timeout=10000)
        page.wait_for_selector('[data-testid="studio-library-import-file"]', timeout=10000)
        page.wait_for_timeout(700)
        return
    if state == "editar":
        page.goto(server.address + "/projects/hod/documentation")
        page.wait_for_selector('[data-testid="studio-docs-reader-title"]', timeout=30000)
        page.wait_for_timeout(900)
        page.locator('[data-testid="studio-docs-edit"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-docs-editor"]', timeout=10000)
        page.wait_for_selector('[data-testid="studio-docs-editor-text"]', timeout=10000)
        page.wait_for_timeout(700)
        return
    if state == "asignar":
        page.goto(server.address + "/projects/hod/milestones")
        page.wait_for_selector(f'[data-testid="studio-plan-task"][data-task-id="{hod101}"]', timeout=30000)
        page.wait_for_timeout(900)
        page.locator('[data-testid="studio-plan-assign-open"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-plan-assign-panel"]', timeout=10000)
        page.wait_for_selector('[data-testid="studio-plan-preview-btn"]', timeout=10000)
        page.wait_for_timeout(700)
        return
    if state == "sustituir":
        page.goto(server.address + "/projects/hod/decisions")
        page.wait_for_selector('[data-testid="studio-adr-reader-title"]', timeout=30000)
        page.wait_for_timeout(900)
        page.locator('[data-testid="studio-adr-substitute"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-panel"]', timeout=10000)
        page.wait_for_selector('[data-testid="studio-adr-review-note"]', timeout=10000)
        page.wait_for_timeout(700)
        return
    if state in ("api", "catalogo", "consola"):
        page.goto(server.address + "/projects/hod/agents")
        page.wait_for_selector('[data-testid="studio-agents-tab-catalog"]', timeout=30000)
        page.wait_for_timeout(700)
        if state == "catalogo":
            page.locator('[data-testid="studio-agents-tab-catalog"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-agents-catalog-row"]', timeout=30000)
        elif state == "api":
            page.wait_for_selector('[data-testid="studio-agents-hero"]', timeout=30000)
            page.locator('[data-testid="studio-agents-api"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-agents-api-panel"]', timeout=10000)
            page.wait_for_selector('[data-testid="studio-agents-api-panel"] pre', timeout=10000)
        else:
            page.locator('[data-testid="studio-agents-tab-console"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-console-input"]', timeout=30000)
            page.locator('[data-testid="studio-console-contract"]').get_by_text("nextPreview").wait_for(timeout=30000)
        page.wait_for_timeout(900)
        return
    if state == "simular":
        page.goto(server.address + "/projects/hod/recipes")
        page.wait_for_selector('[data-testid="studio-recipes-preview"]', timeout=30000)
        page.wait_for_timeout(700)
        page.locator('[data-testid="studio-recipes-preview"]').click(timeout=10000)
        page.locator('[data-testid="studio-recipes-result"]').get_by_text("candidatas").wait_for(timeout=20000)
        page.wait_for_timeout(700)
        return
    if state == "responder":
        page.goto(server.address + "/projects/hod/board?needsFeedback=true")
        page.wait_for_selector(f'[data-testid="studio-feedback-responder-{hod103}"]', timeout=30000)
        page.wait_for_timeout(900)
        page.locator(f'[data-testid="studio-feedback-responder-{hod103}"]').click(timeout=10000)
        page.wait_for_selector('[data-testid="studio-task-panel"]', timeout=15000)
        page.wait_for_selector('[data-testid^="studio-answer-"]', timeout=10000)
        page.wait_for_timeout(900)
        return
    # Remaining 334 routes (18 served views minus the states above).
    page.goto(server.address + ROUTE_URL[state])
    waits = {
        "portfolio": '[data-testid="studio-portfolio"]',
        "library": '[data-testid="studio-library-summary"]',
        "board": '[data-testid="studio-task-card"]',
        "drafts": '[data-testid="studio-drafts-item"]',
        "docs": '[data-testid="studio-docs-reader-title"]',
        "adr": '[data-testid="studio-adr-reader-title"]',
        "agents": '[data-testid="studio-agents-task-select"]',
        "recipes": '[data-testid="studio-recipes-preview"]',
        "execution": '[data-testid="studio-executions-empty"]',
        "review": '[data-testid="studio-reviews-detail"]',
        "stats": '[data-testid="studio-stats-status-card"]',
        "archive": '[data-testid="studio-archive-item"]',
        "settings": '[data-testid="studio-settings"]',
        "guide": '[data-testid="studio-guide-title"]',
        "sync": '[data-testid="sync-review-open"]',
    }
    if state == "mine":
        page.wait_for_selector('[data-testid="studio-mine"]', timeout=30000)
        page.wait_for_function(
            "() => (document.querySelector('[data-testid=\"studio-mine\"]')?.textContent || '').includes('ND-102')",
            timeout=30000)
    elif state == "plan":
        page.wait_for_selector(f'[data-testid="studio-plan-task"][data-task-id="{hod101}"]', timeout=30000)
    elif state == "feedback":
        page.wait_for_selector(f'[data-testid="studio-feedback-card-{hod103}"]', timeout=30000)
    elif state == "agents":
        page.wait_for_selector(waits[state], timeout=30000)
        page.wait_for_function(
            "() => { const r = document.querySelector('[data-testid=\"studio-agents-reservation\"]');"
            " const t = document.querySelector('[data-testid=\"studio-agents-next-title\"]');"
            " return Boolean(r && r.textContent.includes('Libre') && t && (t.textContent||'').trim().length > 0); }",
            timeout=30000)
    elif state == "settings":
        page.wait_for_selector(waits[state], timeout=30000)
        page.wait_for_function(
            "() => ((document.querySelector('[data-testid=\"studio-settings-project-line\"]') || {}).textContent || '').includes('project-hod')",
            timeout=20000)
    elif state == "guide":
        page.wait_for_selector(waits[state], timeout=30000)
        page.wait_for_selector('[data-testid="studio-guide-start-coordinate-three-projects"]', timeout=30000)
    else:
        page.wait_for_selector(waits[state], timeout=30000)
    if state == "review":
        page.wait_for_selector('[data-testid="studio-reviews-apply"]', timeout=30000)
    page.wait_for_timeout(1000)


def _reference_path335(kit_root: Path, row: dict[str, str]) -> Path:
    return kit_root / row["Referencia"]


def capture_all138(browser: Any, server: WsServer, kit_root: Path,
                   out_dir: Path, r9_28_rows: list[dict[str, str]],
                   allocated: dict[str, Any]) -> list[dict[str, Any]]:
    """Capture and pixel-measure every R9-28 reference on this server."""
    cases: list[dict[str, Any]] = []
    by_size: dict[tuple[int, int], list[dict[str, str]]] = {}
    for row in r9_28_rows:
        by_size.setdefault((int(row["Ancho"]), int(row["Alto"])), []).append(row)
    for (width, height), rows in by_size.items():
        theme_init = "light"
        density_init = "comfortable"
        contexts: dict[str, Any] = {}
        # Per-state init overrides (oscuro/compacto) need their own
        # context; the rest share one context per size.
        base_ctx = browser.new_context(
            viewport={"width": width, "height": height}, locale="en-US",
            timezone_id="Europe/Madrid", color_scheme="light")
        base_ctx.add_init_script(
            "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
            "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}")
        contexts["base"] = base_ctx
        try:
            for row in rows:
                state = row["Estado"]
                ctx = base_ctx
                if state in ("oscuro", "compacto"):
                    c = browser.new_context(
                        viewport={"width": width, "height": height}, locale="en-US",
                        timezone_id="Europe/Madrid", color_scheme="light")
                    th = "dark" if state == "oscuro" else theme_init
                    dn = "compact" if state == "compacto" else density_init
                    c.add_init_script(
                        "try { localStorage.setItem('hodei.studioNavigation', 'on');"
                        " localStorage.setItem('hodei-local-actor', 'Ilargia');"
                        f" localStorage.setItem('backlog-theme', '{th}');"
                        f" localStorage.setItem('hodei.taskDensity', '{dn}'); }} catch (e) {{}}")
                    ctx = c
                page = ctx.new_page()
                reference = _reference_path335(kit_root, row)
                box = region_box(state, width, height)
                inherited = inherited_edge_flat335(state, width)
                tol = edge_tolerance(width)
                edge_pass = (inherited["edge_max_delta"] is not None
                             and float(inherited["edge_max_delta"]) <= tol)
                flat_pass = (inherited["flat_max_delta"] is not None
                             and float(inherited["flat_max_delta"]) <= FLAT_TOLERANCE)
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
                    "budget": {"edge_px": row.get("Borde px"), "flat_rgb": row.get("Color RGB"),
                               "pixel_threshold_rgb": row.get("Umbral RGB"),
                               "max_pct": row.get("Máximo %")},
                }
                try:
                    try:
                        page.clock.set_fixed_time(FIXED_TIME_UTC)
                    except Exception:
                        pass
                    _prepare_state335(page, server, state, allocated)
                    page.evaluate("document.fonts.ready")
                    shot = out_dir / f"{state}-{width}.png"
                    try:
                        page.screenshot(path=str(shot), animations="disabled")
                    except Exception:
                        # Transient Chromium protocol failure ("Unable to
                        # capture screenshot") observed once in the first
                        # HDB-344 run (plan-1440): re-prepare once and
                        # retry; a second failure still records NOT_RUN.
                        case["screenshot_retry"] = True
                        _prepare_state335(page, server, state, allocated)
                        page.evaluate("document.fonts.ready")
                        page.screenshot(path=str(shot), animations="disabled")
                    pixels = pixel_compare334(reference, shot, box)
                    inherited_complete = bool(inherited["found"] and edge_pass and flat_pass)
                    verdict = ("REQUIERE_REVISION"
                               if pixels.get("verdict") == "REQUIERE_REVISION" and inherited_complete
                               else "DIFERENCIA")
                    case.update({
                        "verdict": verdict, "pixel_verdict": pixels.get("verdict"),
                        "pct_over_threshold": pixels.get("pct_over_threshold"),
                        "pixels_over": pixels.get("pixels_over"),
                        "region_pixels": pixels.get("region_pixels"),
                        "outlier_bbox": pixels.get("outlier_bbox"),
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
    return cases


def _slug335(title: str) -> str:
    import unicodedata
    decomposed = unicodedata.normalize("NFKD", title.lower())
    ascii_title = "".join(c for c in decomposed if not unicodedata.combining(c))
    return re.sub(r"[^a-z0-9]+", "-", ascii_title).strip("-")


def _sdk_read335(binary: Path, hod_dir: Path, task_id: str,
                 work_root: Path) -> dict[str, Any]:
    """BoardsClient over CliTransport task.view (HDB-331 J3 pattern)."""
    sdk_dist = work_root / "sdk-dist"
    sdk_src = REPO_ROOT / "crates" / "hodei-boards" / "sdk" / "client.ts"
    build = subprocess.run(
        ["bun", "build", str(sdk_src), "--target=node", f"--outdir={sdk_dist}"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        check=False, timeout=120, cwd=str(hod_dir))
    if build.returncode != 0 or not (sdk_dist / "client.js").is_file():
        return {"ok": False, "detail": (build.stdout + build.stderr)[-300:]}
    script = work_root / "sdk_read344.mjs"
    script.write_text(
        "import { BoardsClient, CliTransport } from \"./sdk-dist/client.js\";\n"
        "const client = new BoardsClient(new CliTransport(process.argv[2]), process.argv[3]);\n"
        "const r = client.executeDeclarative({ op: \"task.view\", payload: { id: process.argv[4] }, profile: \"read\" });\n"
        "console.log(JSON.stringify({ status: r.status, code: r.code, id: r.data?.task?.id ?? r.data?.id ?? null, title: r.data?.task?.title ?? r.data?.title ?? null }));\n",
        encoding="utf-8")
    proc = subprocess.run(
        ["node", str(script), str(binary), str(hod_dir), task_id],
        cwd=str(hod_dir), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, check=False, timeout=120)
    lines = [ln for ln in proc.stdout.splitlines() if ln.strip().startswith("{")]
    doc = json.loads(lines[-1]) if lines else {}
    return {"ok": proc.returncode == 0 and bool(doc), "doc": doc,
            "exit": proc.returncode, "stderr_tail": proc.stderr.strip()[-200:]}


def _mock_gui_server(body: bytes) -> tuple[ThreadingHTTPServer, str]:
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):  # noqa: N802
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args: Any) -> None:
            pass

    httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    return httpd, f"http://127.0.0.1:{httpd.server_address[1]}"


def run_cycle_and_negatives(browser: Any, binary: Path, server: WsServer,
                            hod_dir: Path, work_root: Path,
                            bundle: dict[str, Any],
                            seed_hod101: str = "HOD-101") -> dict[str, Any]:
    """Two agents + one person cycle, surface probes and 5 negatives.

    Actors: Ada creates and proposes (CLI), Ane reserves (HTTP API,
    the SDK surface) and documents (GUI evidence), Ilargia reviews
    and applies (GUI, the person). Correlation reads back through
    CLI, API, SDK and GUI; the server is restarted before reopening.
    """
    steps: dict[str, Any] = {}
    surfaces: dict[str, Any] = {}
    negatives: dict[str, Any] = {}
    state: dict[str, Any] = {"project": "HOD"}

    def step(name: str, fn: Any) -> Any:
        try:
            detail = fn() or {}
            steps[name] = {"result": "PASS", "detail": detail}
            return detail
        except Exception as exc:  # noqa: BLE001
            steps[name] = {"result": "FAIL",
                           "detail": {"error": f"{type(exc).__name__}: {str(exc)[:400]}"}}
            return steps[name]["detail"]

    def set_actor(page: Any, name: str) -> None:
        if not page.url.startswith(server.address):
            page.goto(server.address + "/projects/hod/review")
            page.wait_for_selector('[data-testid="studio-reviews"]', timeout=30000)
        page.evaluate("(n) => { try { localStorage.setItem('hodei-local-actor', n); } catch (e) {} }", name)

    # 1) Crear: Ada via CLI.
    def do_create() -> dict[str, Any]:
        tasks_dir = hod_dir / "backlog" / "tasks"
        before = {p.name for p in tasks_dir.glob("*.md")} if tasks_dir.is_dir() else set()
        code, out = _run_cli(binary, hod_dir, ["task", "create", MARKER_TITLE, "--ac", "Reabrir tras reiniciar y correlacionar recibos"])
        after = {p.name for p in tasks_dir.glob("*.md")} if tasks_dir.is_dir() else set()
        new_names = sorted(after - before)
        task_id = title = None
        if len(new_names) == 1:
            fm = _frontmatter335(tasks_dir / new_names[0])
            task_id, title = fm.get("id"), fm.get("title")
        state.update({"task_id": task_id, "created_title": title})
        assert code == 0 and task_id and title == MARKER_TITLE, out.strip()[-300:]
        return {"actor": "Ada", "surface": "CLI", "id": task_id, "title": title,
                "cli_exit": code}

    step("crear-agenteA-cli", do_create)
    task_id = state.get("task_id")

    # 2) Reservar: Ane via HTTP API (SDK surface), re-read by CLI explain.
    def do_reserve() -> dict[str, Any]:
        assert task_id, "no task id from crear"
        status, doc = _api_call(server, "POST", f"/projects/hod/api/tasks/{task_id}/claim",
                                {"actor": "Ane", "leaseTtlSeconds": 3600})
        state["claim_status"] = status
        state["claim_doc"] = doc
        assert status == 200, f"claim status={status} doc={str(doc)[:300]}"
        st2, elig = _api_call(server, "GET", f"/projects/hod/api/tasks/{task_id}/eligibility?actor=Ane")
        cli_doc = _cli_json(binary, hod_dir, ["task", "explain", task_id, "--actor", "Ane", "--json"])
        gen = doc.get("generation") or elig.get("claimGeneration") or cli_doc.get("claimGeneration")
        state["generation"] = gen
        assert elig.get("claimHolderSubject") == "Ane" or cli_doc.get("claimHolderSubject") == "Ane", (elig, cli_doc)
        return {"actor": "Ane", "surface": "API", "status": status,
                "generation": gen, "holder_api": elig.get("claimHolderSubject"),
                "holder_cli": cli_doc.get("claimHolderSubject"),
                "claim_state_cli": cli_doc.get("claimState")}

    step("reservar-agenteB-api", do_reserve)

    # 3) Proponer: Ada via CLI change preview.
    def do_propose() -> dict[str, Any]:
        assert task_id, "no task id"
        input_path = hod_dir / ".hdb344-preview-input.json"
        input_path.write_text(json.dumps(
            {"items": [{"taskId": task_id, "edit": {"title": REVISED_TITLE}}]}), encoding="utf-8")
        try:
            doc = _cli_json(binary, hod_dir,
                            ["task", "change", "preview", "--actor", "Ada",
                             "--input", str(input_path), "--json"])
        finally:
            input_path.unlink(missing_ok=True)
        token = doc.get("token")
        state["token"] = token
        assert token, str(doc)[:300]
        return {"actor": "Ada", "surface": "CLI", "token": token,
                "task_id": (doc.get("items") or [{}])[0].get("taskId") if doc.get("items") else task_id}

    step("proponer-agenteA-cli", do_propose)
    token = state.get("token")

    # 4) Revisar: Ilargia (persona) in the GUI review tray, applies.
    def do_review() -> dict[str, Any]:
        assert task_id and token, "missing id/token"
        ctx = browser.new_context(viewport={"width": 1440, "height": 900},
                                  locale="en-US", timezone_id="Europe/Madrid",
                                  color_scheme="light")
        ctx.add_init_script(
            "try { localStorage.setItem('hodei.studioNavigation', 'on'); } catch (e) {}")
        page = ctx.new_page()
        try:
            set_actor(page, "Ilargia")
            page.goto(server.address + f"/projects/hod/review?proposal={token}")
            page.wait_for_selector('[data-testid="studio-reviews"]', timeout=30000)
            page.wait_for_timeout(700)
            page.locator(f'[data-testid="studio-reviews-list-item"][data-task-id="{task_id}"]').first.click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-reviews-detail"]', timeout=10000)
            detail_text = page.locator('[data-testid="studio-reviews-detail"]').inner_text()
            page.locator('[data-testid="studio-reviews-apply"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-reviews-confirm-apply"]', timeout=10000)
            page.locator('[data-testid="studio-reviews-confirm-apply"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-reviews-receipt"]', timeout=15000)
            receipt_text = page.locator('[data-testid="studio-reviews-receipt"]').inner_text()
        finally:
            ctx.close()
        # The applied bandeja entry carries the durable review token
        # (HDB-328 pattern); fall back to the preview token.
        review_token = token
        st_list, bandeja = _api_call(server, "GET", "/projects/hod/api/tasks/changes?actor=Ilargia")
        for proposal in bandeja.get("proposals", []) if isinstance(bandeja, dict) else []:
            items_b = proposal.get("items") or []
            if items_b and items_b[0].get("taskId") == task_id and proposal.get("state") == "applied":
                review_token = proposal.get("token") or token
                break
        st, rev = _api_call(server, "GET",
                            f"/projects/hod/api/tasks/changes/{review_token}/review?actor=Ilargia")
        items = rev.get("items") or []
        receipt = (items[0].get("receipt") or {}) if items else {}
        state["receipt_id"] = receipt.get("receiptId")
        state["resulting_revision"] = receipt.get("resultingRevision")
        state["review_state"] = rev.get("state")
        cli_doc = _cli_json(binary, hod_dir, ["task", "view", task_id, "--json"])
        cli_title = cli_doc.get("title") or (cli_doc.get("task") or {}).get("title")
        state["cli_title_after"] = cli_title
        assert REVISED_TITLE in detail_text, detail_text[:300]
        assert rev.get("state") == "applied", str(rev)[:300]
        assert receipt.get("receiptId") and receipt.get("receiptId") in receipt_text, receipt_text[:300]
        assert cli_title == REVISED_TITLE, cli_title
        return {"actor": "Ilargia", "surface": "GUI+API+CLI", "task_id": task_id,
                "receipt_id": receipt.get("receiptId"),
                "resulting_revision": receipt.get("resultingRevision"),
                "cli_title": cli_title}

    step("revisar-persona-gui", do_review)

    # 5) Documentar: Ane records and Ilargia accepts evidence in the GUI.
    def do_document() -> dict[str, Any]:
        assert task_id, "no task id"
        ctx = browser.new_context(viewport={"width": 1440, "height": 900},
                                  locale="en-US", timezone_id="Europe/Madrid",
                                  color_scheme="light")
        ctx.add_init_script(
            "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
            "localStorage.setItem('hodei-local-actor', 'Ane'); } catch (e) {}")
        page = ctx.new_page()
        try:
            page.goto(server.address + "/projects/hod/agents")
            page.wait_for_selector('[data-testid="studio-agents-task-select"]', timeout=30000)
            page.locator('[data-testid="studio-agents-task-select"]').select_option(value=task_id)
            page.wait_for_timeout(900)
            page.locator('[data-testid="studio-agents-evidence-add"]').click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-agents-evidence-form"]', timeout=10000)
            page.locator('[data-testid="studio-agents-evidence-method"]').fill(
                "Evidencia del ciclo transversal HDB344")
            page.locator('[data-testid="studio-agents-evidence-save"]').click(timeout=10000)
            page.wait_for_function(
                "() => (document.querySelector('[data-testid=\"studio-agents-notice\"]')?.textContent || '').includes('Evidencia registrada')",
                timeout=20000)
            page.locator('[data-testid="studio-agents-evidence-accept"]').first.click(timeout=10000)
            page.wait_for_function(
                "() => (document.querySelector('[data-testid=\"studio-agents-notice\"]')?.textContent || '').includes('Criterio aceptado')",
                timeout=20000)
        finally:
            ctx.close()
        st, report = _api_call(server, "GET", f"/projects/hod/api/tasks/{task_id}/evidence")
        supports = [s for g in (report.get("criteria") or []) for s in (g.get("supports") or [])]
        accepted = any(((s.get("record") or {}).get("acceptor") or {}).get("subject")
                       for s in supports) or any(g.get("acceptances") for g in (report.get("criteria") or []))
        state["evidence_accepted"] = bool(accepted)
        assert accepted, str(report)[:400]
        return {"actor": "Ane->Ilargia", "surface": "GUI+API", "task_id": task_id,
                "accepted": bool(accepted), "supports": len(supports)}

    step("documentar-agenteB-gui", do_document)

    # Surfaces per served contract (GUI/CLI/SDK/API executed above).
    surfaces["gui"] = {"parity": "EXECUTED", "steps": ["revisar-persona-gui", "documentar-agenteB-gui"]}
    surfaces["cli"] = {"parity": "EXECUTED", "steps": ["crear-agenteA-cli", "proponer-agenteA-cli"]}
    surfaces["sdk_api"] = {"parity": "EXECUTED", "steps": ["reservar-agenteB-api"]}
    try:
        sdk = _sdk_read335(binary, hod_dir, str(task_id), work_root) if task_id else {"ok": False}
    except Exception as exc:  # noqa: BLE001
        sdk = {"ok": False, "detail": f"{type(exc).__name__}: {exc}"}
    sdk_ok = bool(sdk.get("ok") and (sdk.get("doc") or {}).get("id") == task_id
                  and (sdk.get("doc") or {}).get("title") == REVISED_TITLE)
    surfaces["sdk_boardsclient"] = {"parity": "EXECUTED" if sdk_ok else "FAIL", "read": sdk}
    steps["sdk-releer-task-view"] = {"result": "PASS" if sdk_ok else "FAIL",
                                     "detail": {"task_id": task_id, "sdk": sdk}}
    try:
        code, out = _run_cli(binary, hod_dir, ["capabilities", "discover", "--surface", "mcp", "--json"])
        mcp_doc = json.loads(out[out.index("{"):]) if code == 0 and "{" in out else {}
        ops = mcp_doc.get("operations") or mcp_doc.get("capabilities") or []
        surfaces["mcp_discover"] = {
            "parity": "NOT_RUN", "cli_exit": code,
            "operation_count": len(ops) if isinstance(ops, list) else None,
            "detail": str(mcp_doc)[:400],
            "note": "discovery executed; live MCP server execution NOT_RUN (see not_run)"}
    except Exception as exc:  # noqa: BLE001
        surfaces["mcp_discover"] = {"parity": "NOT_RUN", "error": f"{type(exc).__name__}: {exc}"}
    try:
        st_env, env_doc = _api_call(server, "GET", "/projects/hod/api/code-mode/environment")
        wproc = subprocess.Popen([str(binary), "code-mode-worker"], cwd=str(hod_dir),
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                 stderr=subprocess.PIPE, text=True)
        try:
            wout, werr = wproc.communicate('{"op":"ping","runId":"hdb344"}\n', timeout=60)
            wcode = wproc.returncode
        except subprocess.TimeoutExpired:
            wproc.kill()
            wout, werr, wcode = "", "worker ping timeout", -1
        worker_doc = {}
        for line in (wout or "").splitlines():
            line = line.strip()
            if line.startswith("{"):
                try:
                    worker_doc = json.loads(line)
                except Exception:
                    worker_doc = {}
                break
        surfaces["code_mode"] = {
            "parity": "NOT_RUN", "environment_status": st_env,
            "environment_ready": env_doc.get("ready"), "environment_reasons": env_doc.get("reasons"),
            "executor": env_doc.get("executor"),
            "worker_op": worker_doc.get("op"), "worker_ready": worker_doc.get("ready"),
            "worker_exit": wcode, "worker_stderr_tail": (werr or "").strip()[-200:] if wcode else "",
            "note": "probe executed; recipe execution NOT_RUN (see not_run)"}
    except Exception as exc:  # noqa: BLE001
        surfaces["code_mode"] = {"parity": "NOT_RUN", "error": f"{type(exc).__name__}: {exc}"}
    try:
        ctx = browser.new_context(viewport={"width": 1440, "height": 900},
                                  locale="en-US", timezone_id="Europe/Madrid",
                                  color_scheme="light")
        pg = ctx.new_page()
        pg.goto(server.address + "/projects/hod/board")
        pg.wait_for_selector('[data-testid="studio-task-card"]', timeout=30000)
        probe = pg.evaluate(
            "() => ({hasModelContext: 'modelContext' in navigator, "
            "keys: Object.keys(navigator).filter(k => k.toLowerCase().includes('model'))})")
        ctx.close()
        surfaces["webmcp_probe"] = {"parity": "NOT_RUN", "probe": probe,
                                     "note": "real-browser WebMCP NOT_RUN (see not_run)"}
    except Exception as exc:  # noqa: BLE001
        surfaces["webmcp_probe"] = {"parity": "NOT_RUN", "error": f"{type(exc).__name__}: {exc}"}

    # Correlation snapshot before restart.
    correlation_before = {
        "project": "HOD", "task_id": task_id, "generation": state.get("generation"),
        "token": token, "receipt_id": state.get("receipt_id"),
        "resulting_revision": state.get("resulting_revision"),
        "title_cli": state.get("cli_title_after"),
        "evidence_accepted": state.get("evidence_accepted"),
    }

    # Negatives (AC3): each must be caught by the control.
    # N1: another GUI with the same API shape (mock double, wrong bundle).
    try:
        bundle_files = bundle.get("files_sha256") or {}
        expected_index = bundle_files.get("index.html")
        mock_body = b"<html><head><title>Otra GUI</title></head><body>doble</body></html>"
        httpd, mock_url = _mock_gui_server(mock_body)
        try:
            with urllib.request.urlopen(mock_url + "/", timeout=10) as resp:
                served = resp.read()
        finally:
            httpd.shutdown()
        served_sha = hashlib.sha256(served).hexdigest()
        caught = served_sha != expected_index
        negatives["otra_gui_mismo_api"] = {
            "caught": bool(caught), "mock_url": mock_url,
            "served_index_sha256": served_sha, "expected_bundle_index_sha256": expected_index,
            "control": "served index must equal the tested bundle index.html; mismatch blocks"}
    except Exception as exc:  # noqa: BLE001
        negatives["otra_gui_mismo_api"] = {"caught": False, "error": f"{type(exc).__name__}: {exc}"}

    # N5: absent agent (claim without actor must be refused).
    try:
        if task_id:
            st_na, doc_na = _api_call(server, "POST", f"/projects/hod/api/tasks/{task_id}/claim",
                                      {"leaseTtlSeconds": 3600})
        else:
            st_na, doc_na = None, {"error": "no task id"}
        negatives["agente_ausente"] = {
            "caught": bool(st_na is not None and st_na >= 400),
            "claim_without_actor_status": st_na, "code": doc_na.get("code")}
    except Exception as exc:  # noqa: BLE001
        negatives["agente_ausente"] = {"caught": False, "error": f"{type(exc).__name__}: {exc}"}

    # N4: duplicate (second apply of an applied token must be refused).
    try:
        if token:
            st_dup, doc_dup = _api_call(server, "POST", "/projects/hod/api/tasks/changes/apply",
                                        {"actor": "Ilargia", "token": token})
        else:
            st_dup, doc_dup = None, {"error": "no token"}
        negatives["duplicado"] = {
            "caught": bool(st_dup is not None and st_dup >= 400),
            "second_apply_status": st_dup, "code": doc_dup.get("code")}
    except Exception as exc:  # noqa: BLE001
        negativos_dup = {"caught": False, "error": f"{type(exc).__name__}: {exc}"}
        negatives["duplicado"] = negativos_dup

    # N2/N3: GUI apply with a forged acknowledgement (no persistence)
    # and with the apply call aborted (disconnected button effect).
    # Both reuse a fresh proposal on HOD-101 seed task via CLI preview
    # by Ada, then drive the review tray as Ilargia.
    def _forged_apply_probe(mode: str) -> dict[str, Any]:
        preview_input = hod_dir / ".hdb344-neg-input.json"
        preview_input.write_text(json.dumps(
            {"items": [{"taskId": seed_hod101, "edit": {"title": "Titulo negativo HDB344"}}]}),
            encoding="utf-8")
        try:
            pdoc = _cli_json(binary, hod_dir,
                             ["task", "change", "preview", "--actor", "Ada",
                              "--input", str(preview_input), "--json"])
        finally:
            preview_input.unlink(missing_ok=True)
        ntoken = pdoc.get("token")
        assert ntoken, str(pdoc)[:300]
        cli_before = _cli_json(binary, hod_dir, ["task", "view", seed_hod101, "--json"])
        title_before = cli_before.get("title") or (cli_before.get("task") or {}).get("title")

        def _forged(route: Any) -> None:
            route.fulfill(status=200, content_type="application/json", body=json.dumps({
                "capability": "hodei-boards/change-proposal@1",
                "receipt": {"batchId": "batch-forged", "items": [{
                    "operationId": "op-forged", "taskId": seed_hod101, "state": "confirmed",
                    "expectedRevision": "0" * 64, "resultingRevision": "f" * 64,
                    "receiptId": "receipt-forged"}]}}))

        def _aborted(route: Any) -> None:
            route.abort()

        handler = _forged if mode == "forged_ack" else _aborted
        ctx = browser.new_context(viewport={"width": 1440, "height": 900},
                                  locale="en-US", timezone_id="Europe/Madrid",
                                  color_scheme="light")
        ctx.add_init_script(
            "try { localStorage.setItem('hodei.studioNavigation', 'on'); } catch (e) {}")
        page = ctx.new_page()
        notice_text = ""
        try:
            set_actor(page, "Ilargia")
            page.goto(server.address + f"/projects/hod/review?proposal={ntoken}")
            page.wait_for_selector('[data-testid="studio-reviews"]', timeout=30000)
            page.wait_for_timeout(700)
            page.locator(f'[data-testid="studio-reviews-list-item"][data-task-id="{seed_hod101}"]').first.click(timeout=10000)
            page.wait_for_selector('[data-testid="studio-reviews-detail"]', timeout=10000)
            page.route("**/api/tasks/changes/apply", handler)
            try:
                page.locator('[data-testid="studio-reviews-apply"]').click(timeout=10000)
                page.wait_for_selector('[data-testid="studio-reviews-confirm-apply"]', timeout=10000)
                page.locator('[data-testid="studio-reviews-confirm-apply"]').click(timeout=10000)
                page.wait_for_timeout(1500)
                if page.locator('[data-testid="studio-reviews-notice"]').count() > 0:
                    notice_text = page.locator('[data-testid="studio-reviews-notice"]').inner_text()
            finally:
                page.unroute("**/api/tasks/changes/apply", handler)
        finally:
            ctx.close()
        cli_after = _cli_json(binary, hod_dir, ["task", "view", seed_hod101, "--json"])
        title_after = cli_after.get("title") or (cli_after.get("task") or {}).get("title")
        persisted = title_after != title_before
        return {"token": ntoken, "title_before": title_before, "title_after_cli": title_after,
                "persisted": bool(persisted), "notice": notice_text[:200]}

    try:
        forged = _forged_apply_probe("forged_ack")
        # Caught iff the ack produced no persistence: the control
        # re-reads by CLI and refuses to count the forged receipt.
        negatives["acuse_sin_persistencia"] = {
            "caught": bool(not forged["persisted"]), **forged,
            "control": "GUI ack without CLI persistence never counts as applied"}
    except Exception as exc:  # noqa: BLE001
        negatives["acuse_sin_persistencia"] = {"caught": False, "error": f"{type(exc).__name__}: {exc}"}
    try:
        aborted = _forged_apply_probe("aborted")
        negatives["boton_desconectado"] = {
            "caught": bool(not aborted["persisted"]), **aborted,
            "control": "button action without persisted effect is detected by CLI re-read"}
    except Exception as exc:  # noqa: BLE001
        negatives["boton_desconectado"] = {"caught": False, "error": f"{type(exc).__name__}: {exc}"}

    cycle_result = "PASS" if all(
        (v.get("result") == "PASS") for v in steps.values()) and steps else "FAIL"
    return {
        "result": cycle_result, "steps": steps, "surfaces": surfaces,
        "negatives": negatives, "correlation_before_restart": correlation_before,
        "state": {k: v for k, v in state.items() if k != "claim_doc"},
    }


def default_binary() -> Path | None:
    return _default_binary_308()


def _repo_status_excluding_evidence() -> str:
    proc = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "status", "--porcelain"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False)
    raw = proc.stdout if proc.returncode == 0 else ""
    lines = [line for line in raw.splitlines() if "compat/evidence/hdb-344" not in line
             and "compat/runner/hdb344" not in line and "pipeline.kts" not in line]
    return "\n".join(lines)


def full_run(args: argparse.Namespace) -> int:
    binary = args.binary or default_binary()
    kit_root: Path = args.kit
    if not binary or not Path(binary).is_file():
        print("HDB344 BLOCKED: release binary not found (build it or pass --binary)")
        return 2
    if not (kit_root / "SHA256SUMS").is_file():
        print(f"HDB344 BLOCKED: kit not found at {kit_root} (pass --kit)")
        return 2
    try:
        from playwright.sync_api import sync_playwright  # noqa: F401
    except Exception as exc:  # noqa: BLE001
        print(f"HDB344 BLOCKED: playwright unavailable: {exc}")
        return 2
    integrity_failures: list[str] = []
    out_dir: Path = args.out
    out_dir.mkdir(parents=True, exist_ok=True)
    if args.workdir:
        work_root = Path(args.workdir)
        work_root.mkdir(parents=True, exist_ok=True)
    else:
        base = Path("/var/mnt/DiscoAgentic/hdb344-run-work")
        base.mkdir(parents=True, exist_ok=True)
        work_root = Path(tempfile.mkdtemp(prefix="hdb344-", dir=str(base)))
    receipt: dict[str, Any] = {
        "format_version": RECEIPT_FORMAT_VERSION,
        "tarea": "HDB-344",
        "alcance": (
            "R9-28 control de aceptacion global sobre el lote completo: las 138 "
            "referencias de Visual.csv (46 estados x 3 tamanos) comparadas en fresco "
            "sobre UN artefacto Rust (build-once), sin regenerar ninguna referencia "
            "desde el candidato; ciclo real de dos agentes (Ada crea/propone por CLI, "
            "Ane reserva por API y documenta en GUI) y una persona (Ilargia revisa y "
            "aplica en GUI) con correlacion proyecto/ID/revision/recibos entre GUI, "
            "CLI, SDK (API y BoardsClient), MCP (descubrimiento), WebMCP (sonda) y "
            "Code Mode (sonda+ping) segun contrato servido, con reapertura tras "
            "reiniciar el servidor; los cinco negativos de AC3 ejecutados contra el "
            "control; veredicto global computado desde los recibos, nunca repintado. "
            "Re-ejecucion HDB-344 sobre el artefacto corregido bundle 163 (base "
            "9048c10d): las 138 capturas son frescas de esta corrida; el ciclo de "
            "dos agentes + persona y los cinco negativos se re-ejecutan en vivo con "
            "el arnes heredado de HDB-335 (que los contiene integrales); los NOT_RUN "
            "por superficie se heredan de HDB-335 con la misma causa y siguen "
            "bloqueando el PASS por regla"),
        "metodo": {
            "references": "kit matrices/Visual.csv R9-28 (138 rows, 138 unique references) verified by SHA against referencia files and SHA256SUMS; the oracle is never regenerated from the candidate",
            "pixels": f"fresh re-measurement per case: share of delivered-region pixels with max RGB difference > {PIXEL_THRESHOLD_RGB} must be <= {MAX_PCT_OVER}%",
            "regions": "content crop x=[234,W) desktop / x=[0,W) mobile, y=[0,H) (rail R9-02 excluded), HDB-334 convention for every state",
            "edges_flats": "inherited, declared per case from the owning task persisted receipt (edge_max_delta/flat_max_delta), tolerances 4px desktop / 6px mobile and +/-5 RGB; a missing inherited value fails the case closed",
            "single_artifact": "every candidate PNG is captured in this run from the one build-once binary whose SHA is recorded in binario; persisted as <state>-<width>.png beside this receipt",
            "cycle": "Ada creates + proposes (CLI task create / task change preview), Ane reserves (POST claim, API) and records evidence (GUI), Ilargia reviews and applies (GUI review tray); correlation re-reads through CLI task view/explain, API eligibility/review/evidence and SDK BoardsClient task.view; server restarted and the task reopened in GUI+CLI+API",
            "negatives": "otra GUI mismo API (mock double serving a foreign index), boton desconectado (apply call aborted in-route, no persisted effect), acuse sin persistencia (forged 200 receipt in-route, CLI re-read unchanged), duplicado (second apply of an applied token), agente ausente (claim without actor); each is caught iff the control re-read refuses it",
            "verdict_rule": "PASS only if all 138 budgets hold, the cycle correlates, every negative is caught and no parity item stands at NOT_RUN; otherwise FAIL (blocked). NOT_RUN never sums as parity",
            "known_deviations": "execution 1280/390 (HDB-329), consola (HDB-331) and the HDB-334 transversal table are recomputed fresh here and returned to their owners; no FAIL is repainted as PASS",
            "durable_after_restart": "receipts, applied revision, claim generation and evidence persist on disk across the restart; the simulated execution effect is per-process (HDB-329 declaration) and is not claimed durable",
        },
    }
    server: WsServer | None = None
    server2: WsServer | None = None
    try:
        visual_rows, manifest = load_visual(kit_root)
        kit_check = verify_references(kit_root, manifest)
        r9_28 = [r for r in visual_rows if r.get("Caso") == "R9-28"]
        manifest_doc = {
            "visual_rows": len(visual_rows), "unique_references": len(manifest),
            "r9_28_rows": len(r9_28),
            "r9_28_states": sorted(set(r["Estado"] for r in r9_28)),
            "sha256sums_entries": kit_check["sha256sums_entries"],
            "entries": [{"reference": e["reference"], "sha256": e["sha256_expected"],
                         "row_count": e["row_count"], "cases": sorted(set(e["cases"])),
                         "sizes": sorted(set(e["sizes"]))} for e in manifest],
        }
        manifest_path = out_dir / "reference-manifest.json"
        manifest_path.write_text(json.dumps(manifest_doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        receipt["kit"] = {
            "unique_references": len(manifest), "visual_rows": len(visual_rows),
            "r9_28_rows": len(r9_28), "r9_28_states": sorted(set(r["Estado"] for r in r9_28)),
            "checked": kit_check["checked"], "missing": kit_check["missing"],
            "altered": kit_check["altered"], "total_reference_bytes": kit_check["total_bytes"],
            "reference_manifest_sha256": sha256_file(manifest_path),
        }
        if kit_check["missing"] or kit_check["altered"] or kit_check["checked"] != len(manifest):
            integrity_failures.append("reference verification failed")
        if len(r9_28) != 138 or len(set(r["Referencia"] for r in r9_28)) != 138:
            integrity_failures.append(f"R9-28 inventory drift: rows={len(r9_28)}")
        if sorted(set(r["Estado"] for r in r9_28)) != STATES46:
            integrity_failures.append(
                f"R9-28 state drift: {sorted(set(r['Estado'] for r in r9_28))} != {STATES46}")
        receipt["binario"] = binary_fingerprint(Path(binary))
        bo_env = os.environ.get("HDB344_BUILD_ONCE", "")
        bo_path = Path(bo_env) if bo_env else None
        if bo_path is not None and bo_path.is_file():
            bo_doc = json.loads(bo_path.read_text(encoding="utf-8"))
            bo_artifact = (bo_doc.get("artifact") or {}).get("sha256")
            receipt["binario"]["build_once_receipt"] = {
                "file": bo_path.name, "sha256": sha256_file(bo_path),
                "source_sha": bo_doc.get("source_sha"), "artifact_sha256": bo_artifact,
                "artifact_matches": bo_artifact == receipt["binario"].get("sha256"),
            }
            if not receipt["binario"]["build_once_receipt"]["artifact_matches"]:
                integrity_failures.append("build-once receipt artifact does not match the tested binary")
        else:
            receipt["binario"]["build_once_receipt"] = "NOT_FOUND"
            integrity_failures.append("build-once receipt not provided (HDB344_BUILD_ONCE)")
        receipt["bundle"] = bundle_fingerprint()
        seed_data = json.loads((kit_root / "referencia" / "pantallas" / "semilla.json").read_text(encoding="utf-8"))
        # HDB-355: pristine seed from the fingerprint cache (binary +
        # seed bytes); alignments below mutate only this run's copy.
        seed_cache = ensure_seed_cache(Path(binary), kit_root)
        master = work_root / "master-seed"
        copy_seed_cache(Path(seed_cache["master"]), master)
        id_map = seed_cache["id_map"]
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
        align_conditions["review_preview"] = "minted per run copy (HDB-334 discipline)"
        receipt["seed"] = {
            "projects": id_map["projects"], "board_counts_hod": id_map["board_counts_hod"],
            "board_counts_ok": counts_ok,
            "allocated": {r["seed_key"]: r.get("allocated_id") for r in id_map["tasks"]},
            "conditions": align_conditions,
            "cache": {**seed_cache["fingerprint_info"],
                      "cache_hit": bool(seed_cache["cache_hit"])},
        }
        allocated = receipt["seed"]["allocated"]
        run_dir = work_root / "run-seed"
        if run_dir.exists():
            shutil.rmtree(run_dir)
        shutil.copytree(master, run_dir)
        preview_run = _seed_review_preview334(Path(binary), run_dir / id_map["projects"]["HOD"]["dir"], str(allocated["HOD-101"]))
        align_conditions["review_preview_token_run"] = preview_run.get("token")
        cycle_dir = work_root / "cycle-seed"
        if cycle_dir.exists():
            shutil.rmtree(cycle_dir)
        shutil.copytree(master, cycle_dir)
        preview_cycle = _seed_review_preview334(Path(binary), cycle_dir / id_map["projects"]["HOD"]["dir"], str(allocated["HOD-101"]))
        align_conditions["review_preview_token_cycle"] = preview_cycle.get("token")
        hod_cycle = cycle_dir / id_map["projects"]["HOD"]["dir"]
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
            cases = capture_all138(browser, server, kit_root, out_dir, r9_28, allocated)
            server.stop()
            server = None
            server2 = WsServer(Path(binary), cycle_dir, work_root / "cycle-server.log", "/api/workspace")
            if not server2.ready():
                integrity_failures.append("cycle server did not become ready")
                raise RuntimeError("cycle server not ready")
            cycle = run_cycle_and_negatives(
                browser, Path(binary), server2, hod_cycle, work_root,
                receipt["bundle"], seed_hod101=str(allocated["HOD-101"]))
            # Reopen after restart.
            cyc_state = cycle.get("state") or {}
            task_id = cyc_state.get("task_id")
            server2.stop()
            server2 = None
            reopen: dict[str, Any] = {}
            try:
                server3 = WsServer(Path(binary), cycle_dir, work_root / "reopen-server.log", "/api/workspace")
                assert server3.ready(), "reopen server not ready"
                try:
                    cli_doc = _cli_json(Path(binary), hod_cycle, ["task", "view", str(task_id), "--json"])
                    cli_title = cli_doc.get("title") or (cli_doc.get("task") or {}).get("title")
                    _, elig = _api_call(server3, "GET",
                                        f"/projects/hod/api/tasks/{task_id}/eligibility?actor=Ane")
                    _, ev = _api_call(server3, "GET", f"/projects/hod/api/tasks/{task_id}/evidence")
                    ctx = browser.new_context(viewport={"width": 1440, "height": 900},
                                              locale="en-US", timezone_id="Europe/Madrid",
                                              color_scheme="light")
                    ctx.add_init_script(
                        "try { localStorage.setItem('hodei.studioNavigation', 'on'); "
                        "localStorage.setItem('hodei-local-actor', 'Ilargia'); } catch (e) {}")
                    pg = ctx.new_page()
                    slug = _slug335(REVISED_TITLE)
                    pg.goto(server3.address + f"/projects/hod/board/{task_id}/{slug}")
                    pg.wait_for_selector('[data-testid="studio-task-panel"]', timeout=20000)
                    gui_title = pg.locator(
                        '[data-testid="studio-task-panel"] [data-testid="studio-task-title"]').input_value()
                    ctx.close()
                    reopen = {
                        "result": "PASS" if (cli_title == REVISED_TITLE and gui_title == REVISED_TITLE
                                             and elig.get("claimHolderSubject") == "Ane") else "FAIL",
                        "task_id": task_id, "cli_title": cli_title, "gui_title": gui_title,
                        "holder_after_restart": elig.get("claimHolderSubject"),
                        "generation_after_restart": elig.get("claimGeneration"),
                        "evidence_groups_after_restart": len(ev.get("criteria") or []),
                    }
                finally:
                    server3.stop()
            except Exception as exc:  # noqa: BLE001
                reopen = {"result": "FAIL", "error": f"{type(exc).__name__}: {str(exc)[:300]}"}
            browser.close()
        cycle["steps"]["reabrir-tras-reinicio"] = {"result": reopen.get("result"), "detail": reopen}
        cycle["reopen"] = reopen
        cycle["result"] = "PASS" if all(
            v.get("result") == "PASS" for v in (cycle.get("steps") or {}).values()) else "FAIL"
        receipt["cycle"] = cycle
        receipt["surfaces"] = cycle.get("surfaces") or {}
        receipt["negatives"] = cycle.get("negatives") or {}
        summary: dict[str, Any] = {}
        for c in cases:
            summary.setdefault(c["verdict"], 0)
            summary[c["verdict"]] = summary.get(c["verdict"], 0) + 1
        receipt["visual"] = {
            "expected_cases": 138, "cases": cases, "summary": summary,
            "failing_cases": recomputed_failing_cases(cases),
        }
        def _prior_cases(task: int) -> dict[str, dict[str, Any]]:
            p = REPO_ROOT / "compat" / "evidence" / f"hdb-{task}" / "receipt.json"
            if not p.is_file():
                return {}
            try:
                doc = json.loads(p.read_text(encoding="utf-8"))
                lst = ((doc.get("visual") or {}).get("cases")) or []
                return {f"{c.get('state')}-{c.get('width')}": c for c in lst}
            except Exception:
                return {}

        def _flips(prior: dict[str, dict[str, Any]]) -> list[dict[str, Any]]:
            now = {f"{c['state']}-{c['width']}": c for c in cases}
            rows: list[dict[str, Any]] = []
            for key in sorted(set(now) | set(prior)):
                a, b = prior.get(key), now.get(key)
                if a is None or b is None:
                    rows.append({"caso": key, "antes": (a or {}).get("verdict"),
                                 "ahora": (b or {}).get("verdict"), "pct_antes": (a or {}).get("pct_over_threshold"),
                                 "pct_ahora": (b or {}).get("pct_over_threshold"), "nota": "caso ausente en un lado"})
                elif a.get("verdict") != b.get("verdict"):
                    rows.append({"caso": key, "antes": a.get("verdict"), "ahora": b.get("verdict"),
                                 "pct_antes": a.get("pct_over_threshold"), "pct_ahora": b.get("pct_over_threshold")})
            return rows

        receipt["comparacion_previas"] = {
            "frente_a_hdb335": _flips(_prior_cases(335)),
            "frente_a_hdb341": _flips(_prior_cases(341)),
            "nota": "volteos de veredicto por caso frente a los recibos persistidos de HDB-335 (artefacto bc8991bb, bundle 158) y HDB-341 (clasificacion A/B/C); los pct son de la region entregada en cada corrida",
        }
        receipt["herencia_hdb335"] = {
            "not_run": "heredados de HDB-335 con la misma causa (MCP en vivo, WebMCP en navegador real, recetas Code Mode, lector real, navegador real de la persona); bloquean el PASS por regla not_run_parity_blocks_pass",
            "ciclo_ac2": "re-ejecutado integro en esta corrida (crear/reservar/proponer/revisar/documentar/reabrir tras reinicio) con el arnes de HDB-335, que lo contiene; supera el minimo heredado + spot-check",
            "negativos_ac3": "re-ejecutados en vivo contra este artefacto (otra GUI mismo API, boton desconectado, acuse sin persistencia, duplicado, agente ausente); ver campo negatives",
            "capturas": "las 138 son frescas de este artefacto; ninguna referencia del kit se regenero desde el candidato",
        }
        receipt["exceptions"] = [
            {"pointer": "compat/evidence/hdb-334/receipt.json deviations_returned",
             "detail": "25 visual DIFERENCIAS + 2 accesibilidad measured by HDB-334; recomputed fresh in this run's 138, never repainted"},
            {"pointer": "compat/evidence/hdb-329/receipt.json",
             "detail": "execution 1280/390 FAIL (HDB-329) recomputed fresh here"},
            {"pointer": "compat/evidence/hdb-331/receipt.json",
             "detail": "consola FAIL (HDB-331) recomputed fresh here as matrix state consola"},
        ]
        receipt["not_run"] = NOT_RUN
        receipt["not_run_parity_blocks_pass"] = True
        evaluated = evaluate_global(receipt)
        receipt["verdict"] = evaluated["verdict"]
        receipt["verdict_detail"] = (
            "global acceptance computed from the 138 fresh region budgets, the "
            "two-agent cycle, the five negatives and the NOT_RUN parity rule; "
            f"blockers: {evaluated['blockers']}")
        receipt["global_blockers"] = evaluated["blockers"]
        receipt["harness_integrity"] = {
            "ok": not integrity_failures, "failures": integrity_failures,
            "repo_status_before_excluding_evidence": _repo_status_excluding_evidence(),
        }
        # Tree isolation: captures ran on the run-seed copy, cycle on
        # the cycle-seed copy; the repo tree must be unchanged apart
        # from this evidence and the runner/pipeline wiring.
        receipt["harness_integrity"]["repo_status_after_excluding_evidence"] = (
            _repo_status_excluding_evidence())
        receipt["receipt_sha256"] = receipt_digest(receipt)
        out_path = out_dir / "receipt.json"
        out_path.write_text(json.dumps(receipt, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"HDB344 verdict={receipt['verdict']} cases={len(cases)} summary={summary}")
        print(f"HDB344 blockers={evaluated['blockers'][:6]}")
        print(f"HDB344 receipt={out_path} sha256={receipt['receipt_sha256']}")
        return 0 if receipt["harness_integrity"]["ok"] else 1
    finally:
        for srv in (server, server2):
            if srv is not None:
                try:
                    srv.stop()
                except Exception:
                    pass


def _synthetic_pass_receipt() -> dict[str, Any]:
    cases = [
        {"state": state, "width": width, "height": 900,
         "verdict": "REQUIERE_REVISION", "pixel_verdict": "REQUIERE_REVISION",
         "pct_over_threshold": 0.5, "edge_max_delta_inherited": 0,
         "edge_tolerance_px": edge_tolerance(width),
         "flat_max_delta_inherited": 0,
         "inherited_found": True, "edge_pass_inherited": True,
         "flat_pass_inherited": True}
        for state in STATES46 for width in CASE_WIDTHS
    ]
    return {
        "format_version": RECEIPT_FORMAT_VERSION,
        "binario": {"path": "synthetic/hodei-boards", "sha256": "0" * 64,
                    "size_bytes": 1},
        "seed": {"projects": {"HOD": {"dir": "project-hod"}},
                 "allocated": {"HOD-101": "HOD-101"}},
        "visual": {"expected_cases": EXPECTED_CASES, "cases": cases,
                   "failing_cases": recomputed_failing_cases(cases)},
        "cycle": {"result": "PASS",
                  "steps": {name: {"result": "PASS"} for name in CYCLE_STEPS}},
        "surfaces": {name: {"parity": "EXECUTED"} for name in SURFACE_KEYS},
        "negatives": {name: {"caught": True} for name in NEGATIVE_KEYS},
        "not_run": [], "not_run_parity_blocks_pass": True,
    }


def self_test() -> int:
    failures: list[str] = []

    def expect(name: str, ok: bool, detail: str = "") -> None:
        print(f"HDB344 SELFTEST {name}: {'PASS' if ok else 'FAIL'} {detail}")
        if not ok:
            failures.append(name)

    # Receipt self-hash + forged receipt detection (HDB-308 negative).
    base = _synthetic_pass_receipt()
    base["receipt_sha256"] = receipt_digest(base)
    ok, _ = verify_receipt_object(base)
    expect("receipt-self-hash", ok)
    forged = forge_receipt(base)
    okf, _ = verify_receipt_object(forged)
    expect("forged-receipt-detected", not okf)
    # Honest base computes PASS.
    expect("evaluate-pass-base", evaluate_global(base)["verdict"] == "PASS")
    # Each AC3 negative, uncaught, must flip the global verdict to FAIL.
    import copy
    for name in NEGATIVE_KEYS:
        mutant = copy.deepcopy(base)
        mutant["negatives"][name] = {"caught": False}
        expect(f"negative-{name}-blocks", evaluate_global(mutant)["verdict"] == "FAIL")
    # Visual budget break blocks; NOT_RUN never counts as parity.
    mutant = copy.deepcopy(base)
    mutant["visual"]["cases"][0]["pct_over_threshold"] = 2.5
    mutant["visual"]["failing_cases"] = recomputed_failing_cases(mutant["visual"]["cases"])
    expect("pixel-over-budget-blocks", evaluate_global(mutant)["verdict"] == "FAIL")
    mutant = copy.deepcopy(base)
    mutant["visual"]["cases"][0]["inherited_found"] = False
    mutant["visual"]["cases"][0]["edge_pass_inherited"] = False
    mutant["visual"]["failing_cases"] = recomputed_failing_cases(mutant["visual"]["cases"])
    expect("missing-inherited-blocks", evaluate_global(mutant)["verdict"] == "FAIL")
    mutant = copy.deepcopy(base)
    mutant["not_run"] = [{"item": "webmcp"}]
    expect("not-run-not-parity", evaluate_global(mutant)["verdict"] == "FAIL")
    mutant = copy.deepcopy(base)
    mutant["cycle"]["result"] = "FAIL"
    expect("cycle-fail-blocks", evaluate_global(mutant)["verdict"] == "FAIL")
    mutant = copy.deepcopy(base)
    mutant["visual"]["expected_cases"] = 137
    expect("inventory-drift-blocks", evaluate_global(mutant)["verdict"] == "FAIL")
    # R10/HDB-347 synthetic manipulations: each must stop approving.
    # Absent evidence classifies NOT_RUN, malformed INVALID, excess FAIL.
    def _r10(name: str, mutate: Any) -> dict[str, Any]:
        m = copy.deepcopy(base)
        mutate(m)
        m["visual"]["failing_cases"] = recomputed_failing_cases(m["visual"]["cases"])
        ev = evaluate_global(m)
        kinds = {d["kind"] for d in ev["blocker_details"]}
        expect(f"r10-{name}-blocked", ev["verdict"] != "PASS",
               f"classification={ev['classification']} kinds={sorted(kinds)}")
        return ev

    ev = _r10("duplicate", lambda m: m["visual"]["cases"].__setitem__(
        1, copy.deepcopy(m["visual"]["cases"][0])))
    expect("r10-duplicate-kinds", {"INVALID", "NOT_RUN"} <=
           {d["kind"] for d in ev["blocker_details"]})
    _r10("no-steps", lambda m: m["cycle"].__setitem__("steps", {}))
    _r10("no-channels", lambda m: m.__setitem__("surfaces", {}))
    _r10("missing-status", lambda m: m["cycle"]["steps"].__setitem__(CYCLE_STEPS[0], {}))
    _r10("wrong-status", lambda m: m["surfaces"]["gui"].__setitem__("parity", "FAILED"))
    _r10("excess-raw-edge", lambda m: m["visual"]["cases"][0].__setitem__(
        "edge_max_delta_inherited", 200))
    ev = _r10("negative-pct", lambda m: m["visual"]["cases"][0].__setitem__(
        "pct_over_threshold", -1))
    expect("r10-negative-pct-invalid", "INVALID" in
           {d["kind"] for d in ev["blocker_details"]})
    _r10("nan-pct", lambda m: m["visual"]["cases"][0].__setitem__(
        "pct_over_threshold", float("nan")))
    _r10("tol-tampered", lambda m: m["visual"]["cases"][0].__setitem__(
        "edge_tolerance_px", 999))
    _r10("missing-binario", lambda m: m.pop("binario", None))
    _r10("missing-seed", lambda m: m.pop("seed", None))
    # Compatible improvement still passes; legacy format stays readable
    # but is never eligible for promotion.
    mutant = copy.deepcopy(base)
    mutant["visual"]["cases"][0]["pct_over_threshold"] = 0
    mutant["visual"]["failing_cases"] = recomputed_failing_cases(mutant["visual"]["cases"])
    expect("r10-better-zero-passes", evaluate_global(mutant)["verdict"] == "PASS")
    mutant = copy.deepcopy(base)
    mutant.pop("format_version", None)
    ev_legacy = evaluate_global(mutant)
    expect("r10-legacy-not-eligible", ev_legacy["verdict"] != "PASS"
           and ev_legacy["classification"] == "INVALID"
           and not ev_legacy["malformed"])
    # HDB-355: version-parametrized evaluator. Default stays at the
    # current writing version (historical receipts unchanged); an
    # explicit next version requires its own format; an unsupported
    # version is INVALID. Promotion rejection holds at every version.
    ev_v3_on_v2 = evaluate_global(base, evaluator_version=3)
    expect("hdb355-v3-evaluator-rejects-v2-receipt",
           ev_v3_on_v2["verdict"] != "PASS"
           and ev_v3_on_v2["classification"] == "INVALID"
           and ev_v3_on_v2["evaluator_version"] == 3)
    mutant_v3 = copy.deepcopy(base)
    mutant_v3["format_version"] = 3
    expect("hdb355-v3-receipt-passes-under-v3",
           evaluate_global(mutant_v3, evaluator_version=3)["verdict"] == "PASS")
    expect("hdb355-v3-receipt-rejected-by-default",
           evaluate_global(mutant_v3)["verdict"] != "PASS")
    ev_unknown = evaluate_global(base, evaluator_version=99)
    expect("hdb355-unknown-evaluator-invalid",
           ev_unknown["verdict"] != "PASS"
           and ev_unknown["classification"] == "INVALID")
    expect("hdb355-default-version-is-current",
           evaluate_global(base)["evaluator_version"] == RECEIPT_FORMAT_VERSION)
    # HDB-355: an honest RED receipt separates collection from
    # promotion -- --verify exits 0 (results obtainable) while
    # --assert-pass exits 1 (promotion blocked). Temp copy only.
    import contextlib as _ctx
    import io as _io
    red = copy.deepcopy(base)
    red["visual"]["cases"][0]["pct_over_threshold"] = 2.5
    red["visual"]["failing_cases"] = recomputed_failing_cases(red["visual"]["cases"])
    red["verdict"] = "FAIL"
    red["receipt_sha256"] = receipt_digest(red)
    with tempfile.TemporaryDirectory() as _td:
        _red_path = Path(_td) / "receipt.json"
        _red_path.write_text(json.dumps(red, ensure_ascii=False, indent=2) + "\n",
                             encoding="utf-8")
        _captured = _io.StringIO()
        with _ctx.redirect_stdout(_captured):
            _verify_rc = verify_mode(_red_path)
            _assert_rc = assert_pass_mode(_red_path)
        expect("hdb355-red-collects-but-promotion-blocks",
               _verify_rc == 0 and _assert_rc == 1,
               f"verify_rc={_verify_rc} assert_rc={_assert_rc}")
    # Tampering a TEMPORARY COPY of the persisted evidence + rehash must
    # be caught as MALFORMED-REPAINTED in both modes (the self-hash over
    # the rewritten body verifies again, so shape assertions decide).
    # The persisted receipt is only read, never written here.
    import contextlib
    import io
    evidence_path = REPO_ROOT / "compat" / "evidence" / "hdb-344" / "receipt.json"

    def _tamper_source() -> dict[str, Any]:
        if evidence_path.is_file():
            return json.loads(evidence_path.read_text(encoding="utf-8"))
        synth = _synthetic_pass_receipt()
        synth["verdict"] = "PASS"
        return synth

    def _modes_on_tampered_copy(mutated: dict[str, Any]) -> tuple[int, int, str]:
        mutated["receipt_sha256"] = receipt_digest(mutated)
        with tempfile.TemporaryDirectory() as td:
            copy_path = Path(td) / "receipt.json"
            copy_path.write_text(
                json.dumps(mutated, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
            captured = io.StringIO()
            with contextlib.redirect_stdout(captured):
                verify_rc = verify_mode(copy_path)
                assert_rc = assert_pass_mode(copy_path)
            return verify_rc, assert_rc, captured.getvalue()

    def _tamper_expected_cases(m: dict[str, Any]) -> None:
        m["visual"]["expected_cases"] = 137

    def _tamper_delete_negative(m: dict[str, Any]) -> None:
        m["negatives"].pop("duplicado", None)

    def _tamper_not_run_flag(m: dict[str, Any]) -> None:
        m["not_run_parity_blocks_pass"] = False

    def _tamper_failing_cases(m: dict[str, Any]) -> None:
        recorded = m["visual"].get("failing_cases") or []
        m["visual"]["failing_cases"] = recorded[1:] or ["bogus-0"]

    for sub_name, tamper, token in (
        ("tamper-a-expected_cases-137-caught", _tamper_expected_cases, "expected_cases==138"),
        ("tamper-b-negative-key-deleted-caught", _tamper_delete_negative, "negatives.duplicado"),
        ("tamper-c-not_run_parity_blocks_pass-false-caught", _tamper_not_run_flag, "not_run_parity_blocks_pass==True"),
        ("tamper-d-failing_cases-altered-caught", _tamper_failing_cases, "failing_cases==recomputed"),
    ):
        mutated = _tamper_source()
        tamper(mutated)
        vrc, arc, out = _modes_on_tampered_copy(mutated)
        expect(sub_name, vrc != 0 and arc != 0 and MALFORMED_LABEL in out and token in out,
               f"verify_rc={vrc} assert_rc={arc}")
    # Region convention + identical-image pixel budget.
    expect("region-desktop", region_box("board", 1440, 900) == (234, 0, 1440, 900))
    expect("region-mobile", region_box("board", 390, 844) == (0, 0, 390, 844))
    try:
        from PIL import Image
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "same.png"
            Image.new("RGB", (300, 200), (10, 20, 30)).save(str(p))
            res = pixel_compare334(p, p, (234, 0, 300, 200))
            expect("identical-pixels-zero", res.get("pct_over_threshold") == 0.0
                   and res.get("verdict") == "REQUIERE_REVISION", str(res))
    except ImportError as exc:
        expect("identical-pixels-zero", False, f"PIL unavailable: {exc}")
    # State inventory: 46 owners x 3 sizes == 138.
    expect("inventory-46x3", len(STATES46) == 46 and len(STATES46) * 3 == 138,
           f"states={len(STATES46)}")
    print(f"HDB344 SELFTEST failures={failures}")
    return 1 if failures else 0


def verify_mode(receipt_path: Path, evaluator_version: int | None = None) -> int:
    """Collection mode (HDB-355): exit 0 on an honest receipt, red or green.

    Results remain obtainable when the product verdict is FAIL; only
    integrity failures (self-hash, structural repaint, recorded vs
    recomputed mismatch) exit 1. The promotion decision is
    :func:`assert_pass_mode`, kept separate so a red receipt blocks
    promotion without blocking change-test collection.
    """
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    ok, detail = verify_receipt_object(receipt)
    print(f"HDB344 VERIFY self-hash: {'PASS' if ok else 'FAIL'} {detail}")
    if not ok:
        return 1
    malformed = structural_errors(receipt)
    if malformed:
        print(f"HDB344 VERIFY {MALFORMED_LABEL}: structural assertions violated: {malformed}")
        return 1
    recomputed = evaluate_global(receipt, evaluator_version=evaluator_version)
    recorded = receipt.get("verdict")
    matches = recomputed["verdict"] == recorded
    print(f"HDB344 VERIFY recomputed-verdict={recomputed['verdict']} recorded={recorded} "
          f"match={matches} blockers={recomputed['blockers'][:4]}")
    if not matches:
        print("HDB344 VERIFY FAIL: recorded verdict does not match recomputation (repaint suspected)")
        return 1
    cases = (receipt.get("visual") or {}).get("cases") or []
    print(f"HDB344 VERIFY cases={len(cases)} kit_checked={(receipt.get('kit') or {}).get('checked')}")
    return 0


def assert_pass_mode(receipt_path: Path, evaluator_version: int | None = None) -> int:
    """Promotion decision (HDB-355): exit 1 while the verdict is not PASS.

    This is the blocking form, run as the final pipeline stage after
    every change-test stage has collected its results. It conserves
    the HDB-347 rejection: FAIL, INVALID (including an ineligible
    format version) and NOT_RUN all block promotion.
    """
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    ok, detail = verify_receipt_object(receipt)
    if not ok:
        print(f"HDB344 R9-28 BLOCKED integrity: {detail}")
        return 1
    malformed = structural_errors(receipt)
    if malformed:
        print(f"HDB344 R9-28 {MALFORMED_LABEL} blocked: structural assertions violated: {malformed}")
        return 1
    recomputed = evaluate_global(receipt, evaluator_version=evaluator_version)
    if recomputed["verdict"] != "PASS":
        print(f"HDB344 R9-28 BLOCKED global={recomputed['verdict']} blockers={recomputed['blockers'][:6]}")
        return 1
    print("HDB344 R9-28 PASS global acceptance admitted")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="HDB-335 R9-28 global acceptance gate")
    parser.add_argument("--binary", type=Path, default=None)
    parser.add_argument("--kit", type=Path,
                        default=Path(os.environ.get("HDB344_KIT", "/tmp/muse-r9-85Tbsb")),
                        help="Extracted Studio R9 kit root")
    parser.add_argument("--out", type=Path,
                        default=REPO_ROOT / "compat" / "evidence" / "hdb-344")
    parser.add_argument("--workdir", type=Path, default=None)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--verify", type=Path, default=None, metavar="RECEIPT")
    parser.add_argument("--assert-pass", type=Path, default=None, metavar="RECEIPT")
    parser.add_argument("--evaluator-version", type=int, default=None,
                        help="Required receipt format for --verify/--assert-pass "
                        "(default: current writing version 2; supported: 2, 3)")
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()
    if args.verify:
        return verify_mode(args.verify, evaluator_version=args.evaluator_version)
    if args.assert_pass:
        return assert_pass_mode(args.assert_pass, evaluator_version=args.evaluator_version)
    return full_run(args)


if __name__ == "__main__":
    sys.exit(main())






