#!/usr/bin/env python3
"""HDB-31 (AG-03) receipt: criterion evidence bound by text hash.

Runs the evidence suites (core unit, local integration across
CLI/MCP/API, hosted gate), the regression suites it touches
(`claims`, `api_local`, `workspace`, `hosted_authorization`,
`mcp_stdio`), checks formatting, then drives the built binary
end-to-end in temporary projects under /tmp: real executed
supports (`--run true`), renumber/edit/delete of criteria,
declared/not-run/blocked/available states, status untouched by
evidence (To Do and Done), export/import revalidation between two
projects, and the acceptance lifecycle (pending, observed-external,
receipt-confirmed, historical). Writes
`compat/evidence/hdb-31/receipt.json` with a per-AC verdict. No
case is PASS unless it was actually exercised here.

Usage: python3 compat/runner/hdb31_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-31 when reachable, else
<repo>/target).
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-31" / "receipt.json"

CASES = [
    ("evidence::tests::sha256_matches_known_vectors", "AC1", "core: SHA-256 vectors (moved implementation)"),
    ("evidence::tests::criterion_identity_survives_renumbering_not_editing", "AC1/AC2", "core: identity survives renumbering, not a one-char edit"),
    ("evidence::tests::executed_pass_is_verified_and_fulfills", "AC1/AC3", "core: executed pass is verified and fulfills"),
    ("evidence::tests::declared_pass_without_execution_never_verifies", "AC3/AC5", "core: declared/imported pass never verifies from assertion or URL"),
    ("evidence::tests::not_run_blocked_failed_and_stale_never_fulfill", "AC3", "core: not-run/blocked/failed/stale never fulfill"),
    ("evidence::tests::report_keeps_history_after_edit_and_delete", "AC2", "core: history kept after edit, delete; renumber keeps fulfilment"),
    ("evidence::tests::acceptance_confirmation_requires_receipt_for_confirmed", "AC7", "core: confirmed only with canonical receipt; Done observed-external"),
    ("pass_survives_renumbering_but_not_edit_or_delete", "AC1/AC2", "CLI: PASS on #2 survives renumbering as same hash; edit/delete go stale"),
    ("declared_not_run_blocked_and_missing_artifact_never_fulfill", "AC3/AC5", "CLI: declared/not-run/blocked/failed distinct; artifact removal degrades verified"),
    ("adding_evidence_never_changes_task_status", "AC4", "CLI negative: task file byte-identical after evidence; Done not reopened"),
    ("export_import_revalidates_and_never_verifies", "AC5/AC2", "CLI: export/import revalidates; missing artifact not-available, present only available"),
    ("claim_evaluation_and_acceptance_are_distinct_records", "AC6/AC7", "CLI: claim/evaluation/acceptance distinct; acceptance pending -> observed-external -> receipt; history preserved"),
    ("same_evidence_across_cli_mcp_and_api", "AC1/AC3/AC6", "surfaces: CLI, MCP stdio and local API agree; MCP cannot claim observed"),
    ("hosted_evidence_list_follows_visibility_without_existence_oracle", "AC3/AC5", "hosted gate: visible principal reads verified evidence; withheld == missing error; writes unsupported"),
]

SUITES = [
    ("evidence_unit", ["cargo", "test", "-p", "hodei-boards-core", "evidence"]),
    ("evidence_local", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence"]),
    ("evidence_hosted", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence_hosted"]),
    ("claims_local", ["cargo", "test", "-p", "hodei-boards", "--test", "claims"]),
    ("api_local", ["cargo", "test", "-p", "hodei-boards", "--test", "api_local"]),
    ("workspace", ["cargo", "test", "-p", "hodei-boards", "--test", "workspace"]),
    ("hosted_authorization", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_authorization"]),
    ("mcp_stdio", ["cargo", "test", "-p", "hodei-boards", "--test", "mcp_stdio"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "targets" / "hdb-31"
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


def make_project(tag, criteria, status="To Do"):
    root = Path(tempfile.mkdtemp(prefix=f"hdb31-{tag}-"))
    for rel in ["backlog/tasks", "backlog/archive/tasks", "backlog/milestones",
                "backlog/archive/milestones", "backlog/drafts", "backlog/docs",
                "backlog/decisions"]:
        (root / rel).mkdir(parents=True, exist_ok=True)
    (root / "backlog/config.yml").write_text(
        '"project_name": "Evidence Receipt"\ndefault_status: "To Do"\n'
        'statuses: ["To Do", "In Progress", "Done"]\nlabels: []\n'
        'date_format: "yyyy-mm-dd"\ntask_prefix: "task"\n'
    )
    write_task(root, criteria, status)
    return root


def write_task(root, criteria, status="To Do"):
    lines = "\n".join(f"- [ ] #{i + 1} {text}" for i, text in enumerate(criteria))
    (root / "backlog/tasks/task-1 - Evidence Work.md").write_text(
        "---\nid: TASK-1\ntitle: Evidence Work\nstatus: " + status + "\n"
        "assignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n"
        "dependencies: []\n---\n\n## Description\n\nBody.\n\n"
        "## Acceptance Criteria\n<!-- AC:BEGIN -->\n" + lines + "\n<!-- AC:END -->\n"
    )


def run_bin(binary, cwd, args):
    proc = subprocess.run(
        [str(binary), *args], cwd=str(cwd), env={**os.environ, "NO_COLOR": "1"},
        capture_output=True, text=True, timeout=120,
    )
    return proc


def cli_json(binary, cwd, args):
    proc = run_bin(binary, cwd, args)
    assert proc.returncode == 0, f"{args} failed: {proc.stderr}"
    return json.loads(proc.stdout)


def group_by_hash(groups, criterion_hash):
    for group in groups:
        if group["criterionHash"] == criterion_hash:
            return group
    raise AssertionError(f"group {criterion_hash} missing in {groups}")


def scenario(binary):
    """End-to-end AC1-AC7 drive in /tmp projects. Returns case list."""
    cases = []

    def case(case_id, ac, title, fn):
        try:
            fn()
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "PASS"})
        except Exception as exc:  # recorded, never hidden
            cases.append({"id": case_id, "ac": ac,
                          "title": f"{title} [{type(exc).__name__}: {exc}]",
                          "status": "FAIL"})

    root = make_project("e2e", ["First criterion holds", "Second criterion renders fast"])
    try:
        record = cli_json(binary, root, ["task", "evidence", "add", "TASK-1",
                                         "--criterion", "2", "--producer", "hdb31-runner",
                                         "--method", "run:true", "--run", "true", "--json"])
        criterion_hash = record["criterionHash"]
        support_id = record["id"]

        def check_ac1():
            assert record["knowledgeClass"] == "observed"
            assert record["result"] == "pass" and record["exitCode"] == 0
            report = cli_json(binary, root, ["task", "evidence", "list", "TASK-1", "--json"])
            group = group_by_hash(report["criteria"], criterion_hash)
            assert group["currentIndex"] == 2
            assert group["fulfilledByVerifiedSupport"] is True
            assert group["supports"][0]["derivedState"] == "verified"
            # Renumber: insert before; identity and fulfilment follow the text.
            write_task(root, ["Inserted first", "First criterion holds",
                              "Second criterion renders fast"])
            report = cli_json(binary, root, ["task", "evidence", "list", "TASK-1", "--json"])
            group = group_by_hash(report["criteria"], criterion_hash)
            assert group["currentIndex"] == 3, group
            assert group["fulfilledByVerifiedSupport"] is True
        case("scenario_ac1_renumber", "AC1", "PASS on #2 keeps hash and fulfilment after renumbering", check_ac1)

        def check_ac2():
            # Edit one character.
            write_task(root, ["Inserted first", "First criterion holds",
                              "Second criterion renders fasT"])
            report = cli_json(binary, root, ["task", "evidence", "list", "TASK-1", "--json"])
            assert all(g["fulfilledByVerifiedSupport"] is False for g in report["criteria"])
            stale = group_by_hash(report["historical"], criterion_hash)
            assert stale["supports"][0]["derivedState"] == "stale"
            assert stale["supports"][0]["record"]["id"] == support_id
            # Delete the criterion.
            write_task(root, ["Inserted first"])
            report = cli_json(binary, root, ["task", "evidence", "list", "TASK-1", "--json"])
            assert len(report["criteria"]) == 1
            stale = group_by_hash(report["historical"], criterion_hash)
            assert stale["supports"][0]["derivedState"] == "stale"
        case("scenario_ac2_edit_delete", "AC2", "edit and delete move evidence to stale history, never reassign", check_ac2)

        def check_ac3():
            write_task(root, ["Alpha criterion", "Beta criterion"])
            for result, state in [("pass", "declared"), ("not-run", "not-run"),
                                  ("blocked", "blocked")]:
                cli_json(binary, root, ["task", "evidence", "add", "TASK-1",
                                        "--criterion", "1", "--producer", "alice",
                                        "--method", "manual", "--result", result, "--json"])
                report = cli_json(binary, root, ["task", "evidence", "list", "TASK-1", "--json"])
                states = [s["derivedState"] for s in report["criteria"][0].get("supports", [])]
                assert state in states, states
                assert report["criteria"][0]["fulfilledByVerifiedSupport"] is False
        case("scenario_ac3_states", "AC3", "declared/not-run/blocked distinct and never fulfill", check_ac3)

        def check_ac4():
            task_file = root / "backlog/tasks/task-1 - Evidence Work.md"
            before = task_file.read_text()
            cli_json(binary, root, ["task", "evidence", "add", "TASK-1",
                                    "--criterion", "2", "--producer", "runner",
                                    "--method", "run:true", "--run", "true", "--json"])
            assert task_file.read_text() == before, "task file mutated by evidence add"
            report = cli_json(binary, root, ["task", "evidence", "list", "TASK-1", "--json"])
            assert report["taskStatus"] == "To Do"
            proc = run_bin(binary, root, ["task", "edit", "TASK-1", "--status", "Done"])
            assert proc.returncode == 0, proc.stderr
            cli_json(binary, root, ["task", "evidence", "add", "TASK-1",
                                    "--criterion", "1", "--producer", "alice",
                                    "--method", "manual", "--result", "blocked", "--json"])
            report = cli_json(binary, root, ["task", "evidence", "list", "TASK-1", "--json"])
            assert report["taskStatus"] == "Done", report["taskStatus"]
        case("scenario_ac4_no_close", "AC4", "evidence leaves To Do untouched and never reopens Done", check_ac4)

        def check_ac6_ac7():
            report = cli_json(binary, root, ["task", "evidence", "list", "TASK-1", "--json"])
            beta = report["criteria"][1]
            sid = beta["supports"][0]["record"]["id"]
            claim = cli_json(binary, root, ["task", "evidence", "claim", "TASK-1",
                                            "--criterion", "2", "--producer", "alice",
                                            "--method", "review", "--support", sid, "--json"])
            assert claim["kind"] == "claim"
            evaluation = cli_json(binary, root, ["task", "evidence", "evaluate", "TASK-1",
                                                 "--criterion", "2", "--producer", "bob",
                                                 "--method", "scope", "--verdict", "not-relevant",
                                                 "--support", sid, "--json"])
            assert evaluation["kind"] == "evaluation" and evaluation["verdict"] == "not-relevant"
            accepted = cli_json(binary, root, ["task", "evidence", "accept", "TASK-1",
                                               "--criterion", "2", "--accept-by", "carol",
                                               "--target-status", "Done", "--support", sid,
                                               "--json"])
            assert accepted["kind"] == "acceptance"
            assert accepted["acceptor"]["subject"] == "carol"
            report = cli_json(binary, root, ["task", "evidence", "list", "TASK-1", "--json"])
            beta = report["criteria"][1]
            assert len(beta.get("claims", [])) == 1
            assert len(beta.get("evaluations", [])) == 1
            confirmations = [a["confirmation"] for a in beta["acceptances"]]
            assert "observed-external" in confirmations, confirmations
            receipted = cli_json(binary, root, ["task", "evidence", "accept", "TASK-1",
                                                "--criterion", "2", "--accept-by", "carol",
                                                "--target-status", "Done", "--receipt", "rcpt-7",
                                                "--support", sid, "--json"])
            assert receipted["canonicalReceipt"] == "rcpt-7"
            report = cli_json(binary, root, ["task", "evidence", "list", "TASK-1", "--json"])
            confirmations = [a["confirmation"] for a in report["criteria"][1]["acceptances"]]
            assert "confirmed-by-receipt" in confirmations, confirmations
            # Editing the text keeps both decisions as history (AC7).
            write_task(root, ["Alpha criterion", "Beta criterium"], status="Done")
            report = cli_json(binary, root, ["task", "evidence", "list", "TASK-1", "--json"])
            assert report["historical"], report
            forms = [a["confirmation"] for g in report["historical"] for a in g.get("acceptances", [])]
            assert forms and all(c == "historical" for c in forms), forms
        case("scenario_ac6_ac7_kinds_acceptance", "AC6/AC7", "claim vs evaluation vs acceptance; pending/observed/receipt; history kept", check_ac6_ac7)

        def check_ac5():
            origin = make_project("export-origin", ["Portable criterion"])
            (origin / "report.txt").write_text("bytes")
            cli_json(binary, origin, ["task", "evidence", "add", "TASK-1",
                                      "--criterion", "1", "--producer", "runner",
                                      "--method", "run:true", "--run", "true",
                                      "--artifact", "report.txt", "--json"])
            export_path = origin / "export.json"
            proc = run_bin(binary, origin, ["task", "evidence", "export", "TASK-1",
                                            "--out", str(export_path)])
            assert proc.returncode == 0, proc.stderr
            dest = make_project("export-dest", ["Portable criterion"])
            proc = run_bin(binary, dest, ["task", "evidence", "import", "TASK-1", str(export_path)])
            assert proc.returncode == 0, proc.stderr
            assert "none verified by the import" in proc.stdout
            report = cli_json(binary, dest, ["task", "evidence", "list", "TASK-1", "--json"])
            support = report["criteria"][0]["supports"][0]
            assert support["derivedState"] == "not-available", support
            assert support["record"]["origin"]["kind"] == "imported"
            assert report["criteria"][0]["fulfilledByVerifiedSupport"] is False
            (dest / "report.txt").write_text("bytes")
            report = cli_json(binary, dest, ["task", "evidence", "list", "TASK-1", "--json"])
            assert report["criteria"][0]["supports"][0]["derivedState"] == "available"
            assert report["criteria"][0]["fulfilledByVerifiedSupport"] is False
        case("scenario_ac5_export_import", "AC5", "import revalidates: missing artifact not-available, present only available", check_ac5)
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
        "task": "HDB-31",
        "milestone": "AG-03",
        "generatedAt": finished,
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "limits": [
            "No binary artifact store: records point at locators, never copy artifacts.",
            "No per-byte event sourcing of executions; exit code and command are recorded.",
            "No productivity scoring; no automatic closure (AC4 is a hard limit).",
            "Hosted evidence writes are not composed (read-only hosted MCP/API view); local profile writes through the file store.",
            "Support withdrawal by the owning authority (SEM-01) is represented as derived not-available/stale only.",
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
