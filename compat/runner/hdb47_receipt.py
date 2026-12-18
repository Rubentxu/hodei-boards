#!/usr/bin/env python3
"""HDB-47 (Agent Skills A05) receipt: adopted evidence and
execution receipts in force.

Runs the focal delta suite (`evidence_delta`, the HDB-47
journeys over the existing `task evidence` / `task execution`
CLI surfaces) plus the regression suites whose contracts it
reuses (evidence local/hosted, execution receipts, fabric
adapter, and the pure core evidence/execution units), then
checks `cargo fmt`. The Fabric *live* server tramo is not
re-run here: it is adopted from the HDB-38 receipt when the
applicable fabric code is unchanged since that receipt's HEAD
(diff computed below); otherwise the adopted case is NOT_RUN.
Writes compat/evidence/hdb-47/receipt.json with per-AC
verdicts. No case is PASS unless exercised here or adopted by
empty diff as described.

Usage: python3 compat/runner/hdb47_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-47 when reachable, else
<repo>/target); TMPDIR chooses where temporary projects live
(keep it outside any Git repository and off a full /tmp).
"""

import json
import os
import re
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-47" / "receipt.json"
HDB38_RECEIPT = REPO / "compat" / "evidence" / "hdb-38" / "receipt.json"

FABRIC_PATHS = [
    "crates/hodei-boards/src/fabric_adapter.rs",
    "crates/hodei-boards/src/fabric_wire.rs",
    "crates/hodei-boards-core/src/fabric.rs",
    "crates/hodei-boards/proto/fabric_control.proto",
]

CASES = [
    ("verdicts_stay_distinct_stale_stales_and_delta_runs_only_pending", "AC1/AC2", "delta: PASS/FAIL/BLOCKED/NOT_RUN distinct; criterion edit stales only its binding; untouched verified reused verbatim; only the pending criterion runs fresh"),
    ("receipt_pass_neither_closes_nor_grants_and_destination_is_rechecked", "AC3/AC4", "receipt: PASS receipt accredits nothing and closes nothing; deterministic binding over another route conflicts; factory delivery to reference harness rejected; demo cross-tenant/actor codes"),
    ("moved_revision_makes_receipt_historical_and_only_the_new_text_runs_fresh", "AC2", "receipt: moved revision makes PASS receipt historical; only the new text runs fresh and associates current"),
    ("receipt_outcomes_stay_distinct_and_authority_is_rechecked_at_use", "AC1/AC3", "service: pass/fail/blocked/not-run producer outcomes kept verbatim and distinct; delegation authority rechecked at projection (unverifiable when revoked)"),
    ("pass_survives_renumbering_but_not_edit_or_delete", "AC1/AC2", "evidence: renumber keeps verified; edit/delete stale to history"),
    ("declared_not_run_blocked_and_missing_artifact_never_fulfill", "AC1", "evidence: declared pass/not-run/blocked/fail and missing artifact never fulfill"),
    ("adding_evidence_never_changes_task_status", "AC4", "evidence: support/claim/evaluation/acceptance never change task bytes or status"),
    ("export_import_revalidates_and_never_verifies", "AC2/AC3", "evidence: import revalidates at destination (not-available/available/stale), never verified by import"),
    ("claim_evaluation_and_acceptance_are_distinct_records", "AC1/AC4", "evidence: claim/evaluation/acceptance distinct; acceptance without receipt pending"),
    ("same_evidence_across_cli_mcp_and_api", "AC3", "evidence: same derived view across CLI, MCP stdio and local API"),
    ("hosted_evidence_list_follows_visibility_without_existence_oracle", "AC3", "hosted: evidence follows visibility; withheld equals missing without oracle"),
    ("moved_revision_keeps_history_and_accredits_nothing_current", "AC2", "execution: moved revision keeps history, accredits nothing current"),
    ("cross_scope_receipts_are_rejected_without_oracles", "AC3", "execution: cross-tenant/source/task/revision/criterion/actor receipts rejected value-free"),
    ("delegation_and_limits_fail_closed", "AC3/AC4", "execution: delegation, delivery budget and deadline fail closed; revoked authority unverifiable"),
    ("cli_demo_and_state_never_touch_the_task_file", "AC4", "execution CLI: demo/state never touch task bytes"),
    ("invented_work_order_on_reference_route_is_rejected", "AC3", "execution: invented work order on non-factory route never binds"),
    ("factory_linkage_and_receipt_attribution_stay_distinct", "AC3", "execution: factory linkage and requester/issuer/delegation attribution stay distinct"),
    ("start_guards_route_endpoint_and_authorization_before_driver", "AC3", "fabric: route/endpoint/authorization guards run before any driver call"),
    ("publication_stays_declared_until_custody_and_never_accredits", "AC4", "fabric: publication stays declared, never accredits"),
    ("foreign_run_page_is_refused_without_moving_cursor", "AC3", "fabric: foreign run page refused without moving cursor"),
    ("evidence::tests::not_run_blocked_failed_and_stale_never_fulfill", "AC1", "core evidence: not-run/blocked/failed/stale never fulfill"),
    ("evidence::tests::report_keeps_history_after_edit_and_delete", "AC1/AC2", "core evidence: report keeps history after edit/delete; renumber keeps fulfillment"),
    ("evidence::tests::acceptance_confirmation_requires_receipt_for_confirmed", "AC4", "core evidence: confirmed only with canonical receipt"),
    ("execution::tests::evaluate_distinguishes_current_historical_and_rejected_without_oracles", "AC1/AC2/AC3", "core execution: current/historical/rejected distinguished without oracles"),
    ("execution::tests::harness_rejects_factory_route_without_impersonating_factory", "AC3", "core execution: harness rejects factory route without impersonating factory"),
]

SUITES = [
    ("evidence_delta", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence_delta"]),
    ("evidence", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence"]),
    ("evidence_hosted", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence_hosted"]),
    ("execution_receipts", ["cargo", "test", "-p", "hodei-boards", "--test", "execution_receipts"]),
    ("fabric_adapter", ["cargo", "test", "-p", "hodei-boards", "--test", "fabric_adapter"]),
    ("core_evidence_execution", ["cargo", "test", "-p", "hodei-boards-core", "--lib", "--", "evidence::", "execution::"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "targets" / "hdb-47"
        if candidate.is_dir():
            return candidate
    return REPO / "target"


def run_cargo(args, env):
    proc = subprocess.run(args, cwd=str(REPO), env=env, capture_output=True, text=True, timeout=1800)
    return proc.returncode, proc.stdout + proc.stderr


def parse_tests(output):
    results = {}
    for line in output.splitlines():
        match = re.match(r"test (\S+) \.\.\. (ok|FAILED)$", line.strip())
        if match:
            results[match.group(1)] = "PASS" if match.group(2) == "ok" else "FAIL"
    return results


def adopted_fabric_live(head):
    """PASS (adopted) only when the fabric code is unchanged
    since the HDB-38 live receipt; NOT_RUN otherwise."""
    try:
        receipt38 = json.loads(HDB38_RECEIPT.read_text(encoding="utf-8"))
        base = receipt38["head"]
    except Exception:
        return "NOT_RUN", "hdb38 receipt unreadable"
    proc = subprocess.run(
        ["git", "diff", "--name-only", f"{base}..{head}", "--", *FABRIC_PATHS],
        cwd=str(REPO), capture_output=True, text=True,
    )
    changed = [line for line in proc.stdout.splitlines() if line.strip()]
    if proc.returncode != 0:
        return "NOT_RUN", f"git diff failed: {proc.stderr.strip()}"
    if changed:
        return "NOT_RUN", f"fabric code changed since {base}: {changed}"
    return "PASS", f"adopted live fabric tramo from HDB-38 receipt at {base}; fabric diff empty"


def main():
    env = dict(os.environ)
    env.pop("BACKLOG_CWD", None)
    env["CARGO_TARGET_DIR"] = str(target_dir())
    cases = []
    test_results = {}
    commands = []
    exit_codes = {}

    for name, args in SUITES:
        commands.append(" ".join(args))
        code, out = run_cargo(args, env)
        exit_codes[name] = code
        results = parse_tests(out)
        test_results.update(results)
        cases.append({
            "id": f"{name}_suite",
            "ac": "AC1",
            "title": f"suite {name} green ({len(results)} tests parsed)",
            "status": "PASS" if code == 0 and results and all(v == "PASS" for v in results.values()) else "FAIL" if results else "NOT_RUN",
        })

    fmt_args = ["cargo", "fmt", "--all", "--", "--check"]
    commands.append(" ".join(fmt_args))
    fmt_code, _fmt_out = run_cargo(fmt_args, env)
    exit_codes["cargo_fmt_check"] = fmt_code

    for name, ac, title in CASES:
        cases.append({"id": name, "ac": ac, "title": title,
                      "status": test_results.get(name, "NOT_RUN")})

    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()
    dirty = subprocess.run(
        ["git", "status", "--porcelain"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()

    fabric_status, fabric_note = adopted_fabric_live(head)
    cases.append({
        "id": "fabric_live_server_tramo",
        "ac": "AC3",
        "title": fabric_note,
        "status": fabric_status,
        "origin": "adopted:HDB-38" if fabric_status == "PASS" else "NOT_RUN",
    })

    cases.append({
        "id": "cargo_fmt_check",
        "ac": "DoD",
        "title": "cargo fmt --all -- --check clean",
        "status": "PASS" if fmt_code == 0 else "FAIL",
    })

    acs = {}
    for case in cases:
        for part in case["ac"].split("/"):
            if part.startswith("AC"):
                if part not in acs:
                    acs[part] = case["status"]
                elif acs[part] == "PASS" and case["status"] != "PASS":
                    acs[part] = case["status"]
                elif acs[part] == "NOT_RUN" and case["status"] == "FAIL":
                    acs[part] = "FAIL"
    finished = datetime.now(timezone.utc).isoformat()

    receipt = {
        "task": "HDB-47",
        "milestone": "Agent Skills A05",
        "generatedAt": finished,
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "delta": {
            "reusedCurrent": [
                "evidence_delta.verdicts_stay_distinct_stale_stales_and_delta_runs_only_pending: untouched verified/blocked/not-run records (same ids, producers, taskRevision provenance) survive a sibling criterion edit; zero spontaneous executions (record count unchanged)",
                "execution_receipts.issue_replays_idempotently_and_conflicts_on_different_content / deliver replay guards: stored receipts replay as duplicates without new attempts (suite re-run fresh here)",
            ],
            "executedFresh": [
                "evidence_delta: only the staled criterion (new text) received a fresh --run execution",
                "evidence_delta.moved_revision_*: only the new criterion text received a fresh request+delivery; the stale PASS receipt stayed historical",
            ],
            "adopted": [
                "fabric live server tramo: HDB-38 receipt (real Fabric server), adopted by empty fabric diff since its HEAD -- see fabric_live_server_tramo case",
                "HDB-31/HDB-35 mechanisms are NOT adopted blind: their suites were re-executed fresh in this run (evidence, evidence_hosted, execution_receipts above)",
            ],
            "producerAndProvenance": "every reused record keeps its original id, producer, method, knowledge class, origin and taskRevision; imported/hosted derivations remain distinct states, never merged into verified",
        },
        "limits": [
            "REVISIONES: la evidencia (HDB-31) liga por identidad de texto del criterio; taskRevision y codeRevision del registro son procedencia declarada y hoy no entran en la derivación (evidence.rs: derive_support_state solo consume presencia del criterio, resultado, ejecución local y artefactos). Un cambio de código no invalida por sí solo un verified; el consumidor compara record.taskRevision/codeRevision si su garantía lo exige. El informe expone la taskRevision corriente pero ningún codeRevision corriente.",
            "REVISIONES (recibos): la ejecución (HDB-35) es estricta: cualquier cambio de bytes de la tarea (incluido cuerpo sin tocar criterios) vuelve histórico el recibo. Reuso cero ante ediciones cosméticas; reconciliación propuesta solo si algún día molesta: ligar el recibo a la identidad del criterio como hace la evidencia, sin tocar el outbox.",
            "DESTINO: el recibo no lleva eco de destination; el destino se comprueba al emitir/entregar (ruta única validada, conflicto por payload ante reemisión con otra ruta/destino, rechazo route-not-served en el harness de referencia y guardas de endpoint/autorización en Fabric). No se añade eco nuevo en HDB-47.",
            "FABRIC LIVE: el tramo con servidor Fabric real no se reejecuta aquí; se adopta del recibo HDB-38 solo si el diff de código Fabric desde su HEAD está vacío (caso fabric_live_server_tramo). La suite fabric_adapter sí se reejecuta en fresco.",
            "TEMPORALES: TMPDIR fuera de /tmp y fuera de todo repo Git (lab/tmp-hdb47 en esta corrida) porque /tmp estaba al 100%; las suites crean proyectos bajo TMPDIR y los borran.",
        ],
    }
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")

    overall_fail = any(c["status"] != "PASS" for c in cases)
    for case in cases:
        print(f"{case['status']:8} {case['ac']:10} {case['id']}")
    print(f"receipt: {EVIDENCE}")
    print(f"verdicts: {acs}")
    return 1 if overall_fail else 0


if __name__ == "__main__":
    sys.exit(main())
