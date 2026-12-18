#!/usr/bin/env python3
"""HDB-27 (HST-03) receipt: hosted authorization adverse matrix.

Runs the Rust integration suite for the hosted profile
(`hosted_authorization`) plus the local compat API suite
(`api_local`) and the workspace suite (`workspace`), proving the
local profile is unchanged without a gate, checks formatting, and
writes `compat/evidence/hdb-27/receipt.json` with a per-AC verdict.
No test result is ever reported as PASS unless cargo ran it here.

Usage: python3 compat/runner/hdb27_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-27 when reachable, else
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
EVIDENCE = REPO / "compat" / "evidence" / "hdb-27" / "receipt.json"

CASES = [
    ("ac1_two_tenants_same_id_title_query_search_counts_facets_isolated",
     "AC1", "two tenants, identical ids/titles/query: search, counts and facets isolated (service)"),
    ("ac1_http_hosted_surfaces_never_cross_tenants",
     "AC1/AC2/AC3", "hosted HTTP tasks/search/export/diagnostics/events never cross tenants"),
    ("ac1_ac2_local_api_hosted_gate_filters_compat_routes",
     "AC1/AC2", "compat local API under hosted gate: auth, per-record filter, search, statistics"),
    ("ac2_mcp_hosted_entry_shares_filter",
     "AC2", "hosted MCP entry shares the evaluator and filter"),
    ("ac3_revocation_cuts_subscription_cursor_and_cache",
     "AC3", "publication revokes: subscription cut, cursor stale, cache purged; draft != effective"),
    ("ac3_cursor_tamper_and_principal_binding",
     "AC3", "opaque cursors are principal/account/revision bound and tamper-evident"),
    ("ac4_export_only_authorized_with_anonymous_coverage",
     "AC4", "hosted export contains only authorized records; coverage names no denied resource"),
    ("ac5_hidden_dependency_never_resolved_nor_leaked",
     "AC5", "hidden dependency is not resolved and leaks no id/title in readiness"),
    ("ac6_schema_trusted_attributes_and_negative_grants",
     "AC6", "schema declares Project/Source/Task + Iam::User/ServiceAccount; text/assignee/relations grant nothing"),
    ("ac7_bundle_diagnostic_no_policy_content_and_action_conversion",
     "AC7", "effective bundle diagnostic exposes revision/schema/account without policy content; ActionId conversion"),
    ("local_api_cleanup_preview_filters_per_record_and_execute_is_partial",
     "AC1/AC2", "gated cleanup preview filters per record (no counts of withheld); execute is partial with anonymous coverage"),
    ("local_api_project_file_requires_owner_read_decision",
     "AC2", "gated project-file requires the owner record read decision before serving content; denial is a uniform not-found"),
    ("local_api_batch_move_reorder_partial_with_anonymous_coverage",
     "AC2/AC4", "gated move/reorder mutate and return only write-authorized records; withheld coverage is anonymous"),
    ("local_api_duplicates_preview_and_repair_are_per_record_partial",
     "AC2", "gated duplicates preview/repair filter per record; repair applies only write-authorized renames"),
    ("local_api_detail_list_search_overview_scrub_hidden_references_and_readiness",
     "AC2/AC5", "gated local list/detail/search/overview/statistics scrub hidden dependencies; readiness blocked but anonymous, graph without the missing node"),
    ("mcp_hosted_get_task_scrubs_hidden_dependencies",
     "AC2/AC5", "hosted MCP get_task scrubs dependencies to withheld records"),
    ("workspace_router_gated_composition_filters_own_routes",
     "AC2", "workspace router composed gated closes its own routes (record-index, records docs, listing) over the effective gate"),
    ("local_api_document_files_put_and_open_require_write_decision",
     "AC2", "gated PUT/open-in-editor on document-files require a per-document Write decision; denial is a uniform not-found with disk untouched"),
    ("local_api_canonical_paths_decide_on_real_owner",
     "AC2", "gated path routes resolve the canonical owner before deciding: symlink alias/linkdir/assets onto withheld records are uniform 404, onto authorized records keep working, escapes confined"),
    ("local_api_documentation_scrubbed_in_local_mcp_and_export",
     "AC2/AC4", "documentation[] entries naming withheld documents are scrubbed by the common rule in local API, hosted MCP and hosted export (external URLs stay)"),
    ("local_api_milestone_mutations_skip_withheld_tasks",
     "AC2/AC4", "gated milestone rename/clear touch and name only write-authorized tasks; withheld task files stay byte-identical with anonymous coverage"),
    ("local_api_demote_cleans_only_authorized_references",
     "AC2", "gated demote cleans references only in write-authorized records; withheld dependents stay byte-identical and unnamed"),
    ("local_api_duplicates_references_text_scrubs_withheld_ids",
     "AC2", "gated duplicates preview/repair wash withheld ids out of references[].text as well as ids[]"),
    ("ac1_ac5_gated_reference_validation_has_no_existence_oracle",
     "AC1/AC5", "gated create/put parent+dependency validation: withheld reference is indistinguishable from missing (status and text, cyclic or not, no cycle path through withheld nodes); visible references and visible-only cycles unchanged; documentation has no existence validation to distinguish"),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        for name in ["hdb-27-fix", "hdb-27"]:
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

    hosted_args = ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_authorization"]
    commands.append(" ".join(hosted_args))
    code, out = run_cargo(hosted_args, env)
    hosted_exit = code
    test_results.update(parse_tests(out))

    local_args = ["cargo", "test", "-p", "hodei-boards", "--test", "api_local"]
    commands.append(" ".join(local_args))
    code, out_local = run_cargo(local_args, env)
    local_exit = code
    local_results = parse_tests(out_local)
    test_results.update(local_results)

    workspace_args = ["cargo", "test", "-p", "hodei-boards", "--test", "workspace"]
    commands.append(" ".join(workspace_args))
    code, out_workspace = run_cargo(workspace_args, env)
    workspace_exit = code
    workspace_results = parse_tests(out_workspace)
    test_results.update(workspace_results)

    fmt_args = ["cargo", "fmt", "--all", "--", "--check"]
    commands.append(" ".join(fmt_args))
    fmt_code, _fmt_out = run_cargo(fmt_args, env)

    for name, ac, title in CASES:
        status = test_results.get(name, "NOT_RUN")
        cases.append({"id": name, "ac": ac, "title": title, "status": status})

    local_parity = (
        "PASS" if local_exit == 0 and local_results and all(v == "PASS" for v in local_results.values())
        else "FAIL" if local_results else "NOT_RUN"
    )
    cases.append({
        "id": "api_local_suite",
        "ac": "AC2",
        "title": "local compat API parity without hosted gate (api_local suite)",
        "status": local_parity,
    })
    workspace_parity = (
        "PASS" if workspace_exit == 0 and workspace_results and all(v == "PASS" for v in workspace_results.values())
        else "FAIL" if workspace_results else "NOT_RUN"
    )
    cases.append({
        "id": "workspace_suite",
        "ac": "AC2",
        "title": "local workspace parity without hosted gate (workspace suite)",
        "status": workspace_parity,
    })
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
        "task": "HDB-27",
        "milestone": "HST-03",
        "generatedAt": finished,
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "commands": commands,
        "exitCodes": {
            "hosted_authorization": hosted_exit,
            "api_local": local_exit,
            "workspace": workspace_exit,
            "cargo_fmt_check": fmt_code,
        },
        "cases": cases,
        "acVerdicts": acs,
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
