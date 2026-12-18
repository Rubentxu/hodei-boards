#!/usr/bin/env python3
"""HDB-30 (AG-02) receipt: shared deterministic context capsules.

Runs the pure context-capsule tests in hodei-boards-core, the
cross-surface integration suite (CLI, local API, local MCP, hosted MCP
and TUI rendering), the TUI unit test and the regression suites the
change touches (api_local, cli, hosted_authorization, hosted_isolation,
semantic_query, claims, evidence, evidence_hosted),
checks formatting, builds the binary and drives the CLI end-to-end in a
temporary project under /tmp: deterministic capsule JSON, structured
BUDGET_INSUFFICIENT without content leaks, checkpoint delta and resync.
Writes compat/evidence/hdb-30/receipt.json with a per-AC verdict. No
case is PASS unless it was actually exercised here.

Usage: python3 compat/runner/hdb30_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <repo>/target).
"""

import json
import os
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-30" / "receipt.json"

CASES = [
    ("context::tests::accepted_capsule_preserves_authority_identity_revision_criteria_and_blockers", "AC1/AC7", "core: authority, identity, revisions, criteria and blockers preserved"),
    ("context::tests::deterministic_content_and_provenance_and_manifest_composition", "AC1/AC2", "core: deterministic content, manifest per source and provenance digest"),
    ("context::tests::budget_insufficient_reports_minimum_without_leaking_content", "AC6", "core: BUDGET_INSUFFICIENT reports minimum unit/counter without hidden content"),
    ("context::tests::delta_explains_changes_and_does_not_mix_snapshots", "AC2", "core: delta explains modified criteria, dependency changes and retired evidence"),
    ("context::tests::checkpoint_other_scope_rejected_and_old_checkpoint_resyncs", "AC3", "core: other tenant/source checkpoint rejected, old checkpoint resyncs explicitly"),
    ("context::tests::embedded_instructions_are_untrusted_data_and_do_not_change_handoff", "AC5", "core: embedded instructions stay untrusted data and never change handoff"),
    ("context::tests::resources_distinguish_consulted_delivered_cited_and_authorization_boundary", "AC7", "core: consulted/delivered/cited kept distinct; capsule is context, not grant"),
    ("cli_capsule_is_deterministic_and_budget_failure_names_minimum", "AC1/AC6", "cli: deterministic capsule JSON and structured budget error without leaks"),
    ("checkpoint_delta_resync_and_scope_rejection", "AC2/AC3", "cli: checkpoint delta, explicit resync and scope rejection"),
    ("cli_api_mcp_and_tui_share_the_same_dto_and_omissions", "AC4", "surfaces: CLI, local API, local MCP and TUI render the same DTO and omissions"),
    ("hosted_capsule_keeps_hosted_authority_and_counts_withheld_blockers", "AC3/AC4/AC7", "hosted MCP: hosted authority, anonymous withheld blockers, rejected foreign checkpoint"),
    ("tui::tests::detail_c_requests_context_capsule_and_context_returns_to_detail", "AC4", "tui: detail key c loads the shared capsule panel and returns to detail"),
]

SUITES = [
    ("context_core", ["cargo", "test", "-p", "hodei-boards-core", "context"]),
    ("context_capsule", ["cargo", "test", "-p", "hodei-boards", "--test", "context_capsule"]),
    ("tui_unit", ["cargo", "test", "-p", "hodei-boards", "--lib", "tui::tests"]),
    ("api_local", ["cargo", "test", "-p", "hodei-boards", "--test", "api_local"]),
    ("cli", ["cargo", "test", "-p", "hodei-boards", "--test", "cli"]),
    ("hosted_authorization", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_authorization"]),
    ("hosted_isolation", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_isolation"]),
    ("semantic_query", ["cargo", "test", "-p", "hodei-boards", "--test", "semantic_query"]),
    ("claims", ["cargo", "test", "-p", "hodei-boards", "--test", "claims"]),
    ("evidence", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence"]),
    ("evidence_hosted", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence_hosted"]),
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
        [str(binary), *args], cwd=str(cwd), capture_output=True, text=True, timeout=120
    )
    return proc.returncode, proc.stdout, proc.stderr


def build_fixture(root):
    for directory in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ]:
        (root / directory).mkdir(parents=True, exist_ok=True)
    (root / "backlog" / "config.yml").write_text(
        '"project_name": "Context Scenario"\n'
        'default_status: "To Do"\n'
        'statuses: ["To Do", "In Progress", "Done"]\n'
        "labels: []\n"
        'date_format: "yyyy-mm-dd"\n'
        'task_prefix: "HDB"\n'
    )

    def task(task_id, title, status, deps, criterion):
        dep_lines = "dependencies: []\n" if not deps else "dependencies:\n" + "".join(
            f"  - {dep}\n" for dep in deps
        )
        content = (
            "---\n"
            f"id: {task_id}\n"
            f"title: {title}\n"
            f"status: {status}\n"
            "assignee: []\n"
            "created_date: '2026-01-01T00:00:00Z'\n"
            "labels: []\n"
            f"{dep_lines}"
            "---\n\n"
            "## Description\n\n"
            f"Body {task_id} SECRET-BODY-MARKER.\n\n"
            "## Acceptance Criteria\n"
            "<!-- AC:BEGIN -->\n"
            f"- [ ] #1 {criterion}\n"
            "<!-- AC:END -->\n"
        )
        (root / "backlog" / "tasks" / f"{task_id.lower()} - {title}.md").write_text(content)

    task("HDB-1", "Main task", "To Do", ["HDB-2"], "Capsule keeps authority and identity")
    task("HDB-2", "Dependency", "In Progress", [], "Dependency criterion")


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

    root = Path(tempfile.mkdtemp(prefix="hdb30-scenario-"))
    try:
        build_fixture(root)

        def check_deterministic():
            code, out, err = run_bin(binary, root, ["context", "HDB-1", "--json"])
            assert code == 0, f"context failed ({code}): {out}{err}"
            first = json.loads(out)
            code, out, _ = run_bin(binary, root, ["context", "HDB-1", "--json"])
            assert code == 0
            second = json.loads(out)
            assert first["schemaVersion"] == "hodei-boards/context-capsule@1"
            assert first["identity"]["taskId"] == "HDB-1"
            assert first["authority"]["handoff"]["grants"] == []
            assert first["authority"]["handoff"]["contextOnly"] is True
            assert first["authority"]["handoff"]["requiresVerificationBeforeEffect"] is True
            assert first["authority"]["handoff"]["embeddedInstructions"] == "untrusted-data"
            assert first["data"]["trust"] == "untrusted-data"
            assert first["data"]["blockers"]["decisive"][0]["dependencyId"] == "HDB-2"
            assert first["provenance"] == second["provenance"]
            assert first["manifest"] == second["manifest"]

        case("scenario_cli_capsule_deterministic", "AC1/AC2/AC7",
             "binary: deterministic capsule JSON with authority, identity, criteria and blockers",
             check_deterministic)

        def check_budget_error():
            code, out, _ = run_bin(binary, root, ["context", "HDB-1", "--budget", "20", "--json"])
            assert code == 1, f"expected exit 1, got {code}"
            document = json.loads(out)
            assert document["code"] == "BUDGET_INSUFFICIENT"
            assert document["unit"] == "bytes"
            assert document["counter"] == "canonical-json-bytes"
            assert document["minimumBudget"] > 20
            assert len(document["authorizedReferences"]) > 0
            assert "SECRET-BODY-MARKER" not in out
            assert "Capsule keeps authority" not in out

        case("scenario_cli_budget_error_names_minimum", "AC6",
             "binary: BUDGET_INSUFFICIENT reports minimum unit/counter and leaks no content",
             check_budget_error)

        def check_delta_and_resync():
            checkpoint = root / "checkpoint.json"
            code, out, err = run_bin(binary, root, [
                "context", "HDB-1", "--json", "--save-checkpoint", str(checkpoint),
            ])
            assert code == 0, f"save checkpoint failed ({code}): {out}{err}"
            first = json.loads(out)
            task = root / "backlog" / "tasks" / "hdb-1 - Main task.md"
            task.write_text(task.read_text().replace(
                "Capsule keeps authority and identity",
                "Capsule keeps authority and identity revised",
            ))
            code, out, err = run_bin(binary, root, [
                "context", "HDB-1", "--json", "--checkpoint", str(checkpoint),
            ])
            assert code == 0, f"delta failed ({code}): {out}{err}"
            second = json.loads(out)
            assert second["delta"]["baseManifestDigest"] == first["provenance"]["manifestDigest"]
            assert second["delta"]["criteriaChanged"] is True
            assert second["delta"]["criteria"]["modified"]
            stale = json.loads(checkpoint.read_text())
            stale["issuedAt"] = 1
            stale_path = root / "stale.json"
            stale_path.write_text(json.dumps(stale))
            code, out, err = run_bin(binary, root, [
                "context", "HDB-1", "--json", "--checkpoint", str(stale_path),
            ])
            assert code == 0, f"resync failed ({code}): {out}{err}"
            resynced = json.loads(out)
            assert resynced["resync"]["reason"] == "checkpoint-too-old"
            assert "delta" not in resynced

        case("scenario_cli_delta_and_resync", "AC2/AC3",
             "binary: checkpoint delta explains changes; stale checkpoint resyncs explicitly",
             check_delta_and_resync)

        def check_foreign_checkpoint():
            checkpoint = root / "checkpoint.json"
            foreign = json.loads(checkpoint.read_text())
            foreign["account"] = "other-tenant"
            foreign["issuedAt"] = 1_900_000_000
            foreign_path = root / "foreign.json"
            foreign_path.write_text(json.dumps(foreign))
            code, out, _ = run_bin(binary, root, [
                "context", "HDB-1", "--json", "--checkpoint", str(foreign_path),
            ])
            assert code == 1, f"expected exit 1, got {code}"
            document = json.loads(out)
            assert document["code"] == "CHECKPOINT_REJECTED"
            assert document["reason"] == "scope-mismatch"

        case("scenario_cli_foreign_checkpoint_rejected", "AC3",
             "binary: checkpoint from another account answered CHECKPOINT_REJECTED",
             check_foreign_checkpoint)
    finally:
        import shutil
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
        "task": "HDB-30",
        "milestone": "AG-02",
        "generatedAt": finished,
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "limits": [
            "The capsule is authorized context only: it carries no credential, grant or claim and requires current verification before any effect.",
            "Budget is measured in the declared unit/counter (bytes / canonical-json-bytes) over the capsule body without omissions, budget, provenance or checkpoint; the minimum mandatory block never truncates.",
            "Per-source revisions are kept without a single monotonic counter: the manifest digest is a provenance hash, not an ordering. External generations are composed through the same manifest entry point but no external generation source is composed by the local CLI in this cut.",
            "The TUI panel renders the same DTO through the shared plain renderer with the default budget; interactive budget/checkpoint parameters are exposed through the CLI, API and MCP surfaces.",
            "The hosted API context route shares the gated corpus and evidence confinement of the other hosted routes; the hosted MCP capsule is proven here, and cross-tenant checkpoint rejection is proven in the pure suite and exercised in the hosted MCP test.",
            "Delta compares exactly two explicit snapshots bound by manifest and snapshot digests; there is no server-side checkpoint store and no merging of snapshots.",
            "Equivalence across requests is the content digest over the measured body plus omissions; the checkpoint issuedAt reflects the request instant and is not part of that digest.",
            "Hosted capsules never name withheld dependencies: hidden blockers are counted anonymously and visible evidence is limited to the visible task store record.",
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
