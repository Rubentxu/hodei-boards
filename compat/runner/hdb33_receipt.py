#!/usr/bin/env python3
"""HDB-33 (HST-05) receipt: hosted isolation of untrusted content.

Runs the isolation suites (unit + hostile integration), the
regression suites it touches (`hosted_authorization`, `api_local`,
`workspace`, `evidence_hosted`, `evidence`, `git_write_integration`),
checks formatting, then drives the built binary end-to-end in a
temporary project under /tmp: the LOCAL compatible profile must
still execute the configured onStatusChange sentinel and evidence
`--run` (observed parity), while the hosted cases above prove the
same commands never run server-side. Writes
`compat/evidence/hdb-33/receipt.json` with a per-AC verdict. No
case is PASS unless it was actually exercised here.

Usage: python3 compat/runner/hdb33_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-33 when reachable, else
<repo>/target).
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-33" / "receipt.json"

CASES = [
    ("ac1_local_status_callback_executes_hosted_refuses_without_spawning", "AC1", "callbacks: local sh -c sentinel created, hosted never spawns"),
    ("ac1_evidence_run_local_executes_hosted_blocked", "AC1", "evidence --run: local executes, hosted Blocked without spawning"),
    ("ac1_git_hooks_run_locally_never_in_hosted_commit", "AC1", "git hooks: local pre-commit runs, hosted commit runs none"),
    ("ac1_hosted_editor_open_refused_local_launches", "AC1", "editor: hosted refuses config editor, local launches it"),
    ("ac2_project_file_traversal_and_symlink_reads_stay_inside", "AC2", "reads: ../, absolute, %2e%2e, backslash and symlinks never leave the root"),
    ("ac2_evidence_store_symlinks_fail_closed_without_writing_outside", "AC2", "evidence store: symlinked .evidence/record fail closed, outside untouched"),
    ("ac2_document_write_with_escaping_docs_dir_denied", "AC2", "writes: docs dir symlink outside refuses the write before any byte lands"),
    ("ac2_task_store_symlink_outside_denied_read_write_create", "AC2", "fix wave: tasks symlinked outside denies read/list/write/create (404), outside byte-identical"),
    ("ac2_task_file_symlink_outside_denied_read_write", "AC2", "fix wave: single task file symlink outside denied on read/write, list stays clean"),
    ("ac2_store_family_symlinks_denied_hosted", "AC2", "fix wave: drafts/archive-tasks/milestones/.locks symlinked outside all denied hosted"),
    ("ac2_completed_and_promote_file_symlinks_denied_hosted", "AC2", "fix wave: completed/ symlinked outside and symlinked draft file on promote both denied hosted"),
    ("ac2_local_task_store_symlink_still_works", "AC2", "fix wave: local profile follows the same symlinked store exactly as before"),
    ("ac2_docs_decisions_dir_symlink_outside_denied_hosted", "AC2", "second fix wave P1-1: docs/decisions dir symlinked outside denies read/list/write (404), inside control serves 200"),
    ("ac2_local_docs_config_symlink_still_works", "AC2", "second fix wave: local profile reads linked docs and writes linked config exactly as before"),
    ("ac2_batch_move_reorder_file_symlink_outside_denied_hosted", "AC2", "second fix wave P1-2: move/reorder with symlinked task file mutates nothing outside and names no withheld id"),
    ("ac2_put_config_symlink_outside_denied_hosted", "AC2", "second fix wave P1-3: PUT config with symlinked config.yml denied 404, outside byte-identical, inside control writes"),
    ("ac2_traversal_guard_rejection_carries_csp", "AC2", "second fix wave P3: guard traversal 404 carries CSP and nosniff via hosted_rejection"),
    ("ac2_cleanup_execute_file_symlink_outside_denied_hosted", "AC2", "second fix wave audit: cleanup/execute with symlinked terminal task archives nothing outside"),
    ("ac2_duplicates_repair_file_symlink_outside_denied_hosted", "AC2", "second fix wave audit: duplicate repair excludes the symlinked duplicate, outside byte-identical"),
    ("ac2_promote_answer_file_symlink_outside_denied_hosted", "AC2", "second fix wave audit: promote-answer with symlinked source task denied, inside control promotes"),
    ("ac2_move_decision_to_workspace_dest_escape_denied_hosted", "AC2", "second fix wave audit: move-to-workspace with escaping destination denied, inside control moves"),
    ("ac2_init_project_dest_escape_denied_hosted", "AC2", "second fix wave audit: init with symlinked backlog destination denied creating nothing outside, inside control initializes"),
    ("ac2_search_and_subdir_symlink_reads_denied_hosted", "AC2", "third fix wave P1-A: search and docs subdirectory symlink reads denied hosted, inside control searches"),
    ("ac2_document_destination_symlink_outside_denied_hosted", "AC2", "third fix wave P1-B: document create/update/archive destinations via symlinked subdir denied, real subdir controls write"),
    ("ac2_workspace_record_index_symlink_denied_hosted", "AC2", "third fix wave P1-A: workspace record-index drops symlinked doc/decision raw content hosted"),
    ("ac2_gitmode_create_lock_escape_denied_hosted", "AC2", "third fix wave P1-C: git-mode create lock via .git/backlog.md symlink denied, clean git mode creates"),
    ("ac2_corpus_subdir_symlink_outside_denied_hosted_export_search_mcp", "AC2", "fourth fix wave P1-1: docs symlink-subdir outside doc dropped at the FilesystemCorpusLoader seam for corpus/list/search/export/HTTP/MCP, clean corpus and real subdir create still serve"),
    ("ac2_hosted_export_milestone_symlink_outside_denied_hosted", "AC2", "fourth fix wave P1-2: symlinked milestone file filtered from hosted_export by the shared canonical criterion, clean milestones still exported"),
    ("ac2_evidence_record_symlink_no_path_leak_hosted", "AC2", "fourth fix wave P3: symlinked evidence record answers uniform hosted 404 with no server path and no content, hosted write stays 503, victim byte-identical"),
    ("ac2_project_file_record_family_fail_closed_hosted", "AC2", "fifth fix wave F2: project-file fails closed for withheld evidence, locks, milestones, archived milestones/drafts and legacy completed task files; editor route shares the gate and authorized task file still serves"),
    ("ac2_mcp_evidence_list_confined_project_root_and_legacy_completed", "AC2", "fifth fix wave F1: hosted MCP task_evidence_list derives .evidence from the confined project root (ancestor tasks/outside store not read, symlinked store fails closed) and serves legacy completed/ layout in-root"),
    ("ac2_hosted_evidence_artifact_locator_confined_hosted", "AC2", "fifth fix wave F3: artifact locators absolute, .. or symlinked outside never reveal external existence (derivedState not-available) while in-root artifact stays available"),
    ("hosted_isolation::tests::file_confined_to_root_rejects_symlink_file_and_subdir_escape", "AC2", "fourth fix wave: shared canonical criterion accepts inside files, rejects final symlinks (even pointing inside) and files reached through symlinked subdirectories"),
    ("hosted_isolation::tests::dir_confined_or_creatable_accepts_missing_inside_rejects_escape", "AC2", "fix wave: missing store dir inside is creatable, escaping or broken-symlink parent refused"),
    ("ac3_request_quota_exhausts_one_tenant_other_tenant_continues", "AC3", "quotas: tenant A's request budget exhausts (429), tenant B unaffected"),
    ("ac3_payload_quota_rejects_cleanly_without_partial_write", "AC3", "quotas: oversized payload rejected (413) with no partial write"),
    ("ac3_chunked_payload_without_content_length_rejected", "AC3", "fix wave: chunked payload without Content-Length rejected (413) on real bytes, small headerless body creates"),
    ("ac3_indexing_quota_limits_search_work_per_tenant", "AC3", "quotas: indexing budget bounds search work per tenant"),
    ("ac3_cancellation_frees_permit_and_preserves_confirmed_write", "AC3", "cancellation: permit freed, result not successful, confirmed write intact"),
    ("ac4_hosted_shell_carries_csp_local_shell_does_not", "AC4", "render: hosted shell carries CSP, local shell unchanged"),
    ("ac4_task_instructions_are_data_never_permissions_or_execution", "AC4", "task text is data: instructions grant nothing and execute nothing"),
    ("hosted_isolation::tests::safe_markdown_neutralizes_active_content", "AC4", "markdown: scripts/handlers/javascript:/data: never survive rendering"),
    ("interfaces::web_assets::tests::export_snapshot_cannot_break_out_of_the_json_script_block", "AC4", "export: snapshot cannot break out of the JSON script block"),
    ("ac5_audit_links_actor_source_revision_outcome_without_secrets", "AC5", "audit: actor/operation/source/revision/outcome linked, no credentials"),
    ("ac5_outbox_pending_is_not_delivered_until_drained", "AC5", "outbox: pending is not delivered until the drain records it"),
    ("audit::tests::drain_delivers_pending_once_with_operation_link", "AC5", "outbox: drain delivers once with operation link (HDB-22)"),
]

SUITES = [
    ("hosted_isolation_unit", ["cargo", "test", "-p", "hodei-boards", "--lib"]),
    ("hosted_isolation", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_isolation"]),
    ("hosted_authorization", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_authorization"]),
    ("api_local", ["cargo", "test", "-p", "hodei-boards", "--test", "api_local"]),
    ("workspace", ["cargo", "test", "-p", "hodei-boards", "--test", "workspace"]),
    ("evidence_hosted", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence_hosted"]),
    ("evidence", ["cargo", "test", "-p", "hodei-boards", "--test", "evidence"]),
    ("git_write_integration", ["cargo", "test", "-p", "hodei-boards", "--test", "git_write_integration"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "targets" / "hdb-33"
        if candidate.is_dir():
            return candidate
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
    return proc.returncode, proc.stdout + proc.stderr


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

    root = Path(tempfile.mkdtemp(prefix="hdb33-scenario-"))
    try:
        fixture = REPO / "compat" / "fixtures" / "hdb16-populated"
        shutil.copytree(fixture, root / "proj")
        proj = root / "proj"
        sentinel = root / "status-callback-ran"
        config = proj / "backlog" / "config.yml"
        text = config.read_text()
        text += f'onStatusChange: "touch {sentinel}"\n'
        config.write_text(text)

        def check_status_callback():
            code, out = run_bin(binary, proj, ["task", "edit", "TASK-1", "-s", "In Progress"])
            assert code == 0, f"task edit failed ({code}): {out}"
            assert sentinel.exists(), "local onStatusChange sentinel was not created"

        case("scenario_local_status_callback_sentinel", "AC1",
             "binary: local CLI status change runs configured onStatusChange sentinel",
             check_status_callback)

        def check_evidence_run():
            run_sentinel = root / "evidence-run-ran"
            code, out = run_bin(binary, proj, [
                "task", "evidence", "add", "TASK-1",
                "--criterion", "2",
                "--run", f"touch {run_sentinel}",
                "--producer", "hdb33-runner",
                "--method", "cmd:touch",
            ])
            assert code == 0, f"evidence add failed ({code}): {out}"
            assert run_sentinel.exists(), "local evidence --run sentinel was not created"

        case("scenario_local_evidence_run_sentinel", "AC1",
             "binary: local CLI evidence --run executes and verifies",
             check_evidence_run)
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
        "task": "HDB-33",
        "milestone": "HST-05",
        "generatedAt": finished,
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "limits": [
            "No generic remote sandbox inside Boards: hosted safety is refusal of supplied commands/hooks/editors plus path confinement and quotas.",
            "The embedded original React bundle renders Markdown client-side; the hosted profile mitigates with a strict CSP (script-src 'self') instead of rewriting the bundle.",
            "Quota counters are per-gate in-process accounting (the composed hosted deployment boundary); durable cross-process quota stores are out of this cut.",
            "Task-corpus loading itself walks the trusted source root (registry-bound); symlink escapes are refused at the gated read/write seams and the evidence/docs stores proven here.",
            "Fix wave (adversarial P1/P2): the hosted guard canonicalizes the whole task-store family (tasks, archive/tasks, drafts, archive/drafts, milestones, archive/milestones, .locks and .locks/create) against the canonical project root and answers the uniform 404 before any handler loads, writes or locks when one escapes; payload quota counts actual body bytes under a bounded read, header or chunked alike. Per-source fail-closed: one escaped directory refuses every gated /api route of that source until fixed.",
            "Second fix wave (P1-1/P1-2/P1-3/P3 + audited surfaces): the guard family also canonicalizes docs, archive/docs, decisions and archive/decisions against the canonical project root (workspace records routes included), and hosted_canonical_document/decision_allows require the containing directory inside the root; batch partitions (move, reorder, cleanup/execute, duplicate repair) treat a non-confined file as not writable with anonymous coverage; put_config, init_project, promote-answer (source file) and move_decision_to_workspace (both ends) confine their single-file/cross-project writes hosted-side; every guard rejection including traversal_denied exits through hosted_rejection with CSP/nosniff. Local profile keeps following symlinks exactly as before.",
            "Third fix wave (second-order cousins at the shared seams): one canonical read criterion in the visible-document/decision loaders (final file not a symlink, canonical file and containing directory inside the canonical root and store dirs) now feeds search, lists, overview scrub sets and the workspace record index alike, so subdir-symlink records surface nowhere hosted; document create/update/archive final destinations pass confine_write/dir confinement against the canonical root before any byte moves (decision archive mirrors it); the git-mode create-lock directory derived from the git common dir joins the guard family, so an escaping .git/backlog.md anchor refuses before any lock is created. Write-seam audit: tasks/milestones/drafts/batches/config/init/promote/move-to-workspace/document-files/evidence/claims destinations are confined as proven in waves 1-2 or refuse hosted-side without writing (evidence POST 503, editor 403, git commits CLI-only); per-task/content-record lock subdirectories ride on the confined .locks directory.",
            "Fourth fix wave (third-order seam hunt P1-1/P1-2/P3): one canonical read criterion now lives in hosted_isolation::file_confined_to_root (final component not a symlink, canonical file and containing directory inside the canonical project root, canonical file under the canonical store dir) and serves both the compat-API visible document/decision/milestone loaders and the FilesystemCorpusLoader retain for tasks, documents and decisions, so a record under a symlinked docs/ subdirectory never enters the hosted corpus (corpus-load, service list/search/export, hosted HTTP export/search and hosted MCP document_search alike); hosted_export filters its directly listed active milestones with the same criterion (milestones/); a gated evidence read whose existing record file fails the criterion answers the uniform 404 Task not found with audit and no server path (other gated store errors answer a uniform message without paths), while the hosted evidence write stays 503. HostedQueryService loader audit: FilesystemCorpusLoader is the only filesystem TrustedCorpusLoader (InMemoryCorpusLoader is seeded, no checkout walk); it loads tasks (active/archived/completed), documents and decisions (all now canonical-retained), loads no drafts-as-such, milestones or evidence records; hosted_export milestones are list_active only and filtered as above; hosted MCP task_evidence_list goes through get_task visibility plus FileEvidenceStore, which already refuses a symlinked .evidence dir/record and maps errors to NotFound without paths; HTTP hosted surfaces, jobs and claims all funnel through the same corpus/service seam. Residual declared, not pursued: a hardlink planted inside the root to a retained outside file still passes the canonical test (planting one requires write access to the server filesystem and git does not transport hardlinks; a blanket nlink refusal would also reject legitimate in-root hardlinks).",
            "Fifth fix wave (third-order seam hunt F1/F2/F3): one shared record-store directory family (tasks active/archived/legacy completed, drafts active/archived, milestones active/archived, docs/decisions active/archived, .locks) feeds both the hosted store guard and the project-file gate, and the project-file gate also fences .evidence (whose gated read/write confinement stays in its own handlers), so a project file under a record-owned directory without an authorized owner fails closed (evidence/locks/milestones/archived drafts/completed included) on read and editor routes; hosted MCP task_evidence_list derives .evidence from the configured project root exposed by the corpus loader (never from task file-path ancestors), confines the evidence directory and record to that root (canonical criterion, symlinked .evidence/record fail closed) and supports legacy completed/ tasks; artifact_state resolves locators only inside the canonical root, rejecting absolute and .. locators lexically, refusing symlinked components without following them and never stat'ing external paths, so the evidence report exposes no external existence oracle and in-root relative artifacts still resolve.",
            "Per-file lock subdirectories under .locks (task-<id>, content-record locks) ride on the confined .locks directory; a planted symlink at that deeper level is refused by lock acquisition contention rather than followed.",
            "Local compatible profile intentionally keeps every observed callback/hook/editor/--run behaviour; hosted restrictions never leak into it.",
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
