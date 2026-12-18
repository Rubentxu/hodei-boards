#!/usr/bin/env python3
"""HDB-35 (INT-01) receipt: ExecutionRequest delivery and receipts.

Runs the pure execution-contract tests in hodei-boards-core, the
integration suite over the durable journal outbox (duplicate and
out-of-order receipts, cross-scope rejection, lost-response
reconciliation, Factory linkage, delegation and limits) and the
regression suites it must not break (hosted_authorization,
hosted_isolation, semantic_query, context_capsule, claims,
evidence), checks formatting, builds the binary and drives it
end-to-end in a temporary project under /tmp: the in-process demo
(all steps ok, deliveries distinct from effects, task file
byte-identical) and cross-process durability of the
unknown-result state. Writes
compat/evidence/hdb-35/receipt.json with a per-AC
verdict. No case is PASS unless it was actually exercised here.

Usage: python3 compat/runner/hdb35_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <repo>/target).
"""

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-35" / "receipt.json"

CASES = [
    ("execution::tests::request_validates_and_digest_is_stable", "AC1", "core: reproducible request bound to concrete revision and criterion"),
    ("execution::tests::work_order_ref_exists_only_on_factory_route", "AC1", "core: exactly one route; WorkOrderRef only on Factory route, WorkOrderSpec exchange name only"),
    ("execution::tests::delegation_must_verify_against_effective_actor_and_authority", "AC1/AC6", "core: delegation verified against effective actor and delegator authority, fail-closed"),
    ("execution::tests::harness_deduplicates_by_identity_and_counts_deliveries_apart_from_effects", "AC2/AC4", "core: harness deduplicates by request identity; deliveries counted apart from effects"),
    ("execution::tests::harness_rejects_factory_route_without_impersonating_factory", "AC5", "core: Factory route rejected explicitly without Factory, zero effects"),
    ("execution::tests::evaluate_distinguishes_current_historical_and_rejected_without_oracles", "AC3", "core: cross-tenant/source/incarnation/actor/request rejected or historical, oracle-free"),
    ("execution::tests::delivery_state_tolerates_out_of_order_receipts", "AC1", "core: delivery state from observed receipts tolerates out-of-order arrival"),
    ("execution::tests::result_receipt_without_run_is_malformed", "AC3", "core: malformed result receipt rejected"),
    ("execution::tests::invented_work_order_on_non_factory_route_never_binds", "AC3/AC1", "core: invented WorkOrderRef on non-Factory route is binding-mismatch; Factory assignment after issuance still binds"),
    ("execution::tests::factory_route_receipt_may_carry_work_order_assigned_after_issuance", "AC1", "core: Factory route receipt may carry the work order assigned after issuance"),
    ("execution::tests::receipt_sequence_boundary_is_the_shared_limit", "AC1", "core: receipt sequence bound is the shared MAX_RECEIPT_SEQUENCE (64)"),
    ("invented_work_order_on_reference_route_is_rejected", "AC3/AC1", "outbox: invented WorkOrderRef on reference route rejected without false Factory link; Factory linkage still works"),
    ("receipt_sequence_boundary_matches_core_limit", "AC1", "outbox: sequence 64 ingests and 65 is malformed, same bound as core"),
    ("fresh_consumer_replay_reports_duplicates_without_burning_attempts", "AC4", "outbox: fresh consumer replays stored receipts as duplicates, no new attempt, no collision"),
    ("deliver_after_lost_response_reconciles_by_lookup_without_new_attempt", "AC4", "outbox: re-delivery after lost response reconciles by lookup before any re-emission"),
    ("cli_replay_reconcile_and_readonly_state_across_processes", "AC4/AC2", "cli: cross-process deliver replay, reconcile by lookup, read-only state, deterministic-id collision fail-closed"),
    ("issue_replays_idempotently_and_conflicts_on_different_content", "AC1/AC4", "outbox: issue replays by identity, conflicts on different content, operation confirmed in journal"),
    ("duplicate_delivery_keeps_receipts_unique_and_effects_single", "AC4", "outbox: repeated delivery keeps receipts unique and one consumer effect"),
    ("lost_response_reads_unknown_and_reconciles_without_reemit", "AC4", "outbox: lost response is unknown-result, reconciled via lookup before any re-emission"),
    ("out_of_order_and_duplicate_receipts_associate_once", "AC2/AC4", "outbox: out-of-order receipts associate once; duplicates replay"),
    ("cross_scope_receipts_are_rejected_without_oracles", "AC3/AC6", "outbox: forged tenant/source/incarnation/actor receipts rejected with value-free codes"),
    ("moved_revision_keeps_history_and_accredits_nothing_current", "AC3", "outbox: moved revision or edited criterion stays historical, never accredits current"),
    ("factory_linkage_and_receipt_attribution_stay_distinct", "AC6", "outbox: requester, effective actor, grant, WorkOrderRef and RunRef stay distinct"),
    ("delegation_and_limits_fail_closed", "AC1/AC6", "outbox: unverified delegation and exhausted budgets fail closed; receiving widens nothing"),
    ("cli_demo_and_state_never_touch_the_task_file", "AC2/AC5", "cli: demo without LLM/Factory/scheduler; task file byte-identical, durable unknown-result"),
]

SUITES = [
    ("execution_core", ["cargo", "test", "-p", "hodei-boards-core", "execution"]),
    ("execution_receipts", ["cargo", "test", "-p", "hodei-boards", "--test", "execution_receipts"]),
    ("hosted_authorization", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_authorization"]),
    ("hosted_isolation", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_isolation"]),
    ("semantic_query", ["cargo", "test", "-p", "hodei-boards", "--test", "semantic_query"]),
    ("context_capsule", ["cargo", "test", "-p", "hodei-boards", "--test", "context_capsule"]),
    ("claims", ["cargo", "test", "-p", "hodei-boards", "--test", "claims"]),
    ("evidence", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    return REPO / "target"


def run_cargo(args, env):
    proc = subprocess.run(args, cwd=str(REPO), env=env, capture_output=True, text=True, timeout=1800)
    return proc.returncode, proc.stdout + proc.stderr


def parse_tests(output):
    results = {}
    for line in output.splitlines():
        line = line.strip()
        if line.startswith("test ") and " ... " in line:
            name, _, outcome = line[5:].partition(" ... ")
            outcome = outcome.strip()
            if outcome in ("ok", "FAILED") and name and " " not in name:
                results[name] = "PASS" if outcome == "ok" else "FAIL"
    return results


def run_bin(binary, cwd, args):
    proc = subprocess.run(
        [str(binary), *args], cwd=str(cwd), env={**os.environ, "NO_COLOR": "1"},
        capture_output=True, text=True, timeout=120,
    )
    return proc


def cli_json(binary, cwd, args):
    proc = run_bin(binary, cwd, args)
    assert proc.returncode == 0, f"{args} failed ({proc.returncode}): {proc.stdout}{proc.stderr}"
    return json.loads(proc.stdout)


def build_fixture(root):
    for directory in [
        "backlog/tasks", "backlog/archive/tasks", "backlog/milestones",
        "backlog/archive/milestones", "backlog/drafts", "backlog/docs", "backlog/decisions",
    ]:
        (root / directory).mkdir(parents=True, exist_ok=True)
    (root / "backlog" / "config.yml").write_text(
        '"project_name": "Execution Receipt"\n'
        'default_status: "To Do"\n'
        'statuses: ["To Do", "In Progress", "Done"]\n'
        "labels: []\n"
        'date_format: "yyyy-mm-dd"\n'
        'task_prefix: "task"\n'
    )
    (root / "backlog" / "tasks" / "task-1 - Execution Work.md").write_text(
        "---\nid: TASK-1\ntitle: Execution Work\nstatus: To Do\n"
        "assignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n"
        "dependencies: []\n---\n\n## Description\n\nBody.\n\n"
        "## Acceptance Criteria\n<!-- AC:BEGIN -->\n"
        "- [ ] #1 Execution result associates without closing\n"
        "<!-- AC:END -->\n"
    )


def scenario(binary):
    cases = []

    def case(case_id, ac, title, fn):
        try:
            fn()
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "PASS"})
        except Exception as error:  # noqa: BLE001 - receipt records the failure detail
            cases.append({
                "id": case_id, "ac": ac, "title": title, "status": "FAIL",
                "detail": f"{type(error).__name__}: {error}",
            })

    root = Path(tempfile.mkdtemp(prefix="hdb35-scenario-"))
    try:
        build_fixture(root)
        task_file = root / "backlog" / "tasks" / "task-1 - Execution Work.md"
        before = hashlib.sha256(task_file.read_bytes()).hexdigest()
        demo_args = ["task", "execution", "demo", "TASK-1", "--criterion", "1",
                     "--actor", "alice", "--now", "1900000000", "--json"]
        report = cli_json(binary, root, demo_args)

        def check_demo():
            assert report["ok"] is True, report
            assert report["factoryPresent"] is False
            assert report["llmUsed"] is False
            assert report["schedulerUsed"] is False
            assert report["taskStatusTouched"] is False
            assert all(step["ok"] for step in report["steps"]), report["steps"]
            names = {step["name"] for step in report["steps"]}
            assert names == {
                "duplicate_delivery_deduplicated",
                "out_of_order_receipts_associated",
                "lost_response_reconciled_before_reemit",
                "cross_scope_and_actor_receipts_rejected",
                "stale_revision_is_history_only",
                "factory_absent_reference_rejects_explicitly",
            }, names
            assert report["harness"]["mainDeliveries"] == 2
            assert report["harness"]["mainEffects"] == 1
            assert report["harness"]["factoryEffects"] == 0
            assert report["crossTenantCode"] == "binding-mismatch"
            assert report["crossActorCode"] == "actor-mismatch"
            assert report["staleCurrentResult"] is None
            assert report["projections"]["main"]["state"] == "admitted"
            assert report["projections"]["main"]["currentResult"]["result"] == "pass"

        case("scenario_demo_all_steps", "AC2/AC4/AC5",
             "binary: demo duplicates/out-of-order/lost/cross-scope/stale/factory-absent all ok", check_demo)

        def check_untouched():
            after = hashlib.sha256(task_file.read_bytes()).hexdigest()
            assert after == before, "task file mutated by execution demo"
            assert "status: To Do" in task_file.read_text()

        case("scenario_task_file_untouched", "AC2",
             "binary: task file byte-identical and still To Do after demo (no automatic Done)", check_untouched)

        def check_durable_unknown():
            cli_json(binary, root, ["task", "execution", "request", "TASK-1", "--criterion", "1",
                                    "--actor", "alice", "--request-id", "exec-runner-1",
                                    "--now", "1900000000", "--json"])
            cli_json(binary, root, ["task", "execution", "deliver", "TASK-1", "--request",
                                    "exec-runner-1", "--actor", "alice", "--now", "1900000000",
                                    "--lose-response", "--json"])
            # A fresh process reads the same durable projection.
            state = cli_json(binary, root, ["task", "execution", "state", "TASK-1",
                                            "--request", "exec-runner-1", "--json"])
            assert state["state"] == "unknown-result", state
            assert state["deliveryAttempts"] == 1
            assert state["receipts"] == []
            assert state["currentResult"] is None

        case("scenario_durable_unknown_result", "AC4",
             "binary: lost response stays unknown-result across processes until reconciled", check_durable_unknown)
    finally:
        shutil.rmtree(root, ignore_errors=True)
    return cases


def main():
    env = dict(os.environ)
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

    build_args = ["cargo", "build", "-p", "hodei-boards"]
    commands.append(" ".join(build_args))
    build_code, _build_out = run_cargo(build_args, env)
    exit_codes["cargo_build"] = build_code
    binary = target_dir() / "debug" / "hodei-boards"
    if build_code == 0 and binary.is_file():
        cases.extend(scenario(binary))
    else:
        cases.append({"id": "scenario_binary", "ac": "AC1",
                      "title": "built binary missing; E2E scenarios NOT_RUN",
                      "status": "NOT_RUN"})

    fmt_args = ["cargo", "fmt", "--all", "--", "--check"]
    commands.append(" ".join(fmt_args))
    fmt_code, _fmt_out = run_cargo(fmt_args, env)
    exit_codes["cargo_fmt_check"] = fmt_code

    for name, ac, title in CASES:
        status = test_results.get(name, "NOT_RUN")
        cases.append({"id": name, "ac": ac, "title": title, "status": status})

    cases.append({
        "id": "cargo_fmt_check",
        "ac": "DoD",
        "title": "cargo fmt --check clean",
        "status": "PASS" if fmt_code == 0 else "FAIL",
    })

    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()
    dirty = subprocess.run(
        ["git", "status", "--porcelain"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()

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
        "task": "HDB-35",
        "milestone": "INT-01",
        "generatedAt": finished,
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "limits": [
            "At-least-once delivery plus consumer dedup is not exactly-once external execution; the outbox composes the HST-02 journal and inherits its no-Git-atomicity semantics.",
            "The reference harness is per-process: CLI deliver/reconcile invocations each run a fresh consumer, so harness effect counts are per-process and stated as such; Boards-side receipt dedup is durable across processes.",
            "No real Factory consumer is composed: a factory-route request is rejected explicitly by the reference harness with zero effects. WorkOrderSpec appears only as an exchange name; the admitted work order authority belongs to Factory.",
            "The external-runner route is part of the typed contract only; the delivery service in this cut delivers to the reference harness.",
            "Receipt enumeration probes consumer sequences 1..MAX_RECEIPT_SEQUENCE (64) through journal point lookups (the journal exposes no operational-receipt list); consumers must sequence contiguously from 1. The bound is one shared constant: core validation, service ingestion and enumeration all enforce 64, and sequence 65 is malformed everywhere.",
            "The deterministic local request id excludes the actor, route, destination, limits and issuance instant (seed: account/source/task/revision/criterion): the same binding asked by another actor or over another route mints the same identity and fails closed at issue with a payload mismatch, never as a silent second request.",
            "Surfaces in this cut: typed contract plus library service plus local CLI. No MCP or HTTP execution surface was added.",
            "Local CLI emission is direct (requester = effective actor, declared local actor, no delegation); verified delegation is available to hosted composition through the shared contract.",
            "A current result receipt associates with its criterion for the evidence rules; it does not accredit the criterion by itself and never moves a task to Done. The service holds no task write path.",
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
