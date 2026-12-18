#!/usr/bin/env python3
"""HDB-32 (HST-04) receipt: federated source projection and owner routing.

Runs the pure core federation tests, the route-authorization unit
tests, the hosted HTTP federation integration suite (real Git
repositories plus failing providers and path authorization), the
regression suites touched (interfaces and registry), checks formatting,
and writes compat/evidence/hdb-32/receipt.json with a per-AC verdict.
No case is PASS unless cargo actually ran it here.

Usage: python3 compat/runner/hdb32_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-32 when reachable, else
<repo>/target).
"""

import json
import os
import re
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-32" / "receipt.json"

SUITES = [
    ("federation_core", ["cargo", "test", "-p", "hodei-boards-core", "federation"]),
    ("authz_unit", ["cargo", "test", "-p", "hodei-boards", "--lib", "authz::tests"]),
    ("federation", ["cargo", "test", "-p", "hodei-boards", "--test", "federation"]),
    ("interfaces", ["cargo", "test", "-p", "hodei-boards", "--test", "interfaces"]),
    ("registry", ["cargo", "test", "-p", "hodei-boards", "--test", "registry"]),
]

CASES = [
    ("federation::tests::same_visible_id_on_two_sources_has_distinct_global_identity",
     "AC1", "core: same visible id on two sources has distinct global identities"),
    ("federation::tests::revision_kinds_stay_distinct",
     "AC6", "core: Git SHA and provider generation stay distinct"),
    ("federation::tests::index_decision_invalidates_on_revision_or_content_change",
     "AC3", "core: external revision or content change invalidates the index"),
    ("federation::tests::advanced_ref_is_a_recoverable_conflict_and_equal_revision_proceeds",
     "AC3/AC6", "core: advanced ref is a recoverable conflict before effect"),
    ("federation::tests::navigation_only_marks_planning_repository_editable",
     "AC5", "core: only the planning repository is editable; code repos/views are navigation"),
    ("federation::tests::external_reference_requires_owner_contract_shape",
     "AC6", "core: external references require an owning product contract"),
    ("ac1_two_sources_same_visible_id_have_distinct_global_ids_and_owner_edit_only_touches_owner",
     "AC1", "HTTP+Git: same visible id differs globally; owner edit only changes its file and ref"),
    ("ac2_failures_permission_and_limits_report_partial_or_unknown_coverage_without_false_absence",
     "AC2", "HTTP: provider failure/permission/limit reports partial or unknown coverage without false absence"),
    ("ac2_withheld_item_within_readable_source_reports_partial_without_leaking_title",
     "AC2", "HTTP: withheld item inside a readable source reports partial coverage without leaking its title"),
    ("federation_routes_enforce_path_authorization_and_fail_closed",
     "AC2/DoD", "HTTP authz: federation routes fail closed and require project/source write scope"),
    ("authz::tests::scope_target_maps_federation_routes_to_project_and_source_actions",
     "DoD", "authz: federation routes resolve to project read/write and source write actions"),
    ("ac3_external_change_invalidates_index_and_advanced_ref_conflicts_before_overwrite",
     "AC3", "HTTP+Git: external change invalidates index; advanced ref conflicts before overwrite"),
    ("ac4_clear_and_rebuild_index_recovers_same_authorized_view_without_side_effects",
     "AC4", "HTTP+Git: clear and rebuild recovers same view with files/refs untouched"),
    ("ac5_navigation_distinguishes_planning_repository_code_repositories_and_views",
     "AC5", "HTTP: navigation distinguishes planning repo, code repos and views; views are not editable"),
    ("ac6_response_preserves_per_source_revision_kinds_and_no_atomic_snapshot",
     "AC6", "HTTP: per-source revision kinds preserved, no atomic snapshot, preconditions revalidated"),
    ("ac1_federation_read_excludes_symlinked_tasks_dir_outside_root",
     "AC1", "HTTP+Git confinement: tasks dir symlinked outside root is not served (query or rebuild); in-root archived item stays served"),
    ("ac1_federation_edit_refuses_symlinked_task_file_outside_root_without_writing",
     "AC1", "HTTP+Git confinement: task file symlinked outside root rejects the edit as not_found before writing; outside hash and owner ref untouched, no server path leaked"),
    ("ac1_federation_read_serves_valid_task_through_in_root_symlinked_tasks_dir",
     "AC1", "HTTP+Git confinement: valid task through an in-root symlinked tasks dir (with in-root linked subdir) is still served"),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        for name in ["hdb-32", "hdb-33", "hdb-27"]:
            candidate = ancestor / "lab" / "targets" / name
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


def main():
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(target_dir())
    cases = []
    test_results = {}
    commands = []
    exit_codes = {}
    suite_results = {}

    for name, args in SUITES:
        commands.append(" ".join(args))
        code, out = run_cargo(args, env)
        exit_codes[name] = code
        results = parse_tests(out)
        suite_results[name] = results
        test_results.update(results)
        cases.append({
            "id": f"{name}_suite",
            "ac": "DoD",
            "title": f"suite {name} green ({len(results)} tests parsed)",
            "status": "PASS" if code == 0 and results and all(v == "PASS" for v in results.values()) else "FAIL" if results else "NOT_RUN",
        })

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
        "task": "HDB-32",
        "milestone": "HST-04",
        "generatedAt": finished,
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "limits": [
            "Federation is a one-way read projection over registered sources; bidirectional synchronization and cross-repository atomic operations are out of scope by task limit.",
            "No global graph service is required or called: external references travel as opaque owner-contract values (ownerProduct/contract/reference).",
            "Derived federation index is in-memory and disposable; rebuilding re-reads canonical sources and registry records without writing tasks, moving refs or invoking provider effects.",
            "LocalGitSourceAdapter tracks a Git commit SHA plus a task-content digest; provider generations are modelled by the adapter port and kept distinct from Git SHAs in the wire response.",
            "When a source read is denied by authorization, the response counts it anonymously in coverage.withheldSources and redacts source identity and items; partiality is reported instead of absence.",
            "Mutation routing accepts only the owner planning source; code repositories, board views and federated read-only sources are never editable copies.",
            "LocalGitSourceAdapter applies the canonical HST-05 criterion (hosted_isolation::file_confined_to_root, as in FilesystemCorpusLoader) at read and write seams: task files not confined to the source root (symlinked file, symlinked tasks dir or subdir escaping the root) are absent from snapshots, digests and the derived index, and edits to them refuse as not_found before any write, leaking no server path.",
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
