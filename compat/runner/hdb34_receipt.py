#!/usr/bin/env python3
"""HDB-34 (AG-04) receipt: reviewed change proposals with recoverable conflicts.

Runs the pure proposal contract suites (core + backlog sidecar), the
local integration suite (`task_changes`: preview/apply parity, conflicts
with original/proposed/current, non-transferable tokens revalidated
against claim, per-item batch receipts with retry reuse and lost-response
reconciliation, Hodei UI receipt gating, baseline batch contract), the
hosted integration suite (`task_changes_hosted`: tenant/actor/scope
binding, hosted claim revalidation, fail-closed without composed claim
service, sidecar confinement), the regression suites it touches (`claims`,
`hosted_claims`, `api_local`, `workspace`, `hosted_authorization`,
`mcp_stdio`, `cli`), checks formatting, then drives the built binary
end-to-end in temporary projects under /tmp: CLI preview/apply, conflict
plus preserved candidate and redo, token binding and claim revalidation,
per-item batch receipts across confirmed/rejected/failed with retry, and
the unchanged Backlog batch contract. Writes
`compat/evidence/hdb-34/receipt.json` with a per-AC verdict. No case is
PASS unless it was actually exercised here.

Usage: python3 compat/runner/hdb34_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-34 when reachable, else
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
EVIDENCE = REPO / "compat" / "evidence" / "hdb-34" / "receipt.json"

CAPABILITY = "hodei-boards/change-proposal@1"
BASELINE_BATCH = "backlog.md/batch@baseline"

CASES = [
    # Pure proposal contract (hodei-boards-core)
    ("proposal::tests::token_is_bound_to_tenant_actor_and_scope", "AC3",
     "core: token bound to tenant, actor and scope; moved targets/nonce rejected"),
    ("proposal::tests::changed_claim_invalidates_the_preview_snapshot", "AC3",
     "core: current claim revalidation fences expired, fenced and new claims"),
    ("proposal::tests::confirmation_requires_pertinent_receipt", "AC4",
     "core: confirmation requires receipt id + resulting revision"),
    ("proposal::tests::batch_receipt_reports_every_state_and_never_overclaims", "AC4",
     "core: batch receipt reports confirmed/rejected/failed/indeterminate and never overclaims"),
    ("proposal::tests::reconciliation_by_identity_avoids_duplicate_effects", "AC4",
     "core: reconciliation by operation identity reuses/observes before repeating"),
    # Backlog proposal sidecar (hodei-boards-backlog)
    ("proposals::tests::preview_draft_and_operation_round_trip", "AC2/AC4",
     "sidecar: preview, draft and operation round trip atomically"),
    ("proposals::tests::invalid_keys_and_symlinked_sidecar_fail_closed", "AC3/AC4",
     "sidecar: invalid keys and symlinked sidecar fail closed"),
    ("proposals::tests::preview_does_not_create_proposals_or_canonical_files", "AC1",
     "sidecar: preview writes no canonical task and no lock"),
    # Local integration (tests/task_changes.rs)
    ("ac1_preview_and_apply_share_validation_and_scope_without_reserving", "AC1",
     "local: preview/apply share validation and scope; preview reserves nothing"),
    ("ac2_conflict_shows_three_states_preserves_candidate_and_allows_redo", "AC2",
     "local: conflict shows original/proposed/current, preserves candidate, redo applies"),
    ("ac3_token_is_not_transferable_and_revalidates_current_claim", "AC3",
     "local: token not transferable and revalidated against current claim"),
    ("ac4_batch_receipts_every_state_and_retry_reuses_confirmed_without_duplicates", "AC4",
     "local: per-item receipts cover every state; retry reuses confirmed without duplicating"),
    ("ac4_lost_response_is_reconciled_by_operation_identity_before_repeating", "AC4",
     "local: lost response reconciled by operation identity before repeating"),
    ("ac5_ui_only_announces_confirmation_with_receipt_and_capability_is_identified", "AC5",
     "local: Hodei UI gates confirmation on receipt; capability additive; baseline batch intact"),
    ("cli_and_mcp_surfaces_share_the_same_change_use_cases", "AC1/AC5",
     "local: CLI and MCP surfaces share the same change use cases"),
    # Hosted integration (tests/task_changes_hosted.rs)
    ("hosted_change_proposals_bind_tenant_actor_scope_and_revalidate_claim", "AC3",
     "hosted: binding tenant/actor/scope, fail-closed without claims, claim revalidation"),
    ("hosted_change_proposals_confine_the_sidecar_to_the_project_root", "AC3/AC5",
     "hosted: escaped .proposals symlink refused and outside byte-identical"),
    # MCP stdio (tests/mcp_stdio.rs)
    ("change_proposal_tools_preview_apply_view_draft_and_redo_share_use_cases", "AC1/AC5",
     "MCP stdio: change proposal tools exposed and share the use cases; baseline edit intact"),
]

SUITES = [
    ("proposal_core_unit", ["cargo", "test", "-p", "hodei-boards-core", "proposal"]),
    ("proposals_store_unit", ["cargo", "test", "-p", "hodei-boards-backlog", "proposals"]),
    ("task_changes_local", ["cargo", "test", "-p", "hodei-boards", "--test", "task_changes"]),
    ("task_changes_hosted", ["cargo", "test", "-p", "hodei-boards", "--test", "task_changes_hosted"]),
    ("claims_local", ["cargo", "test", "-p", "hodei-boards", "--test", "claims"]),
    ("hosted_claims", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_claims"]),
    ("api_local", ["cargo", "test", "-p", "hodei-boards", "--test", "api_local"]),
    ("workspace", ["cargo", "test", "-p", "hodei-boards", "--test", "workspace"]),
    ("hosted_authorization", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_authorization"]),
    ("mcp_stdio", ["cargo", "test", "-p", "hodei-boards", "--test", "mcp_stdio"]),
    ("cli", ["cargo", "test", "-p", "hodei-boards", "--test", "cli"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "targets" / "hdb-34"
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


def make_project(tag, tasks):
    root = Path(tempfile.mkdtemp(prefix=f"hdb34-{tag}-"))
    for rel in [
        "backlog/tasks", "backlog/archive/tasks", "backlog/milestones",
        "backlog/archive/milestones", "backlog/drafts", "backlog/docs",
        "backlog/decisions",
    ]:
        (root / rel).mkdir(parents=True, exist_ok=True)
    (root / "backlog/config.yml").write_text(
        '"project_name": "Change Proposal Receipt"\ndefault_status: "To Do"\n'
        'statuses: ["To Do", "In Progress", "Done"]\nlabels: []\n'
        'date_format: "yyyy-mm-dd"\ntask_prefix: "task"\n'
        'auto_commit: false\nfilesystem_only: true\n'
    )
    for task_id, title in tasks:
        write_task(root, task_id, title)
    return root


def write_task(root, task_id, title, body=None):
    slug = task_id.lower()
    body = body or f"Body {task_id}."
    path = root / f"backlog/tasks/{slug} - {title}.md"
    path.write_text(
        f"---\nid: {task_id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\n"
        "created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n"
        f"## Description\n\n{body}\n"
    )
    return path


def task_path(root, task_id):
    matches = sorted((root / "backlog/tasks").glob(f"{task_id.lower()} - *.md"))
    assert matches, f"task file for {task_id} not found"
    return matches[0]


def task_text(root, task_id):
    return task_path(root, task_id).read_text()


def run_bin(binary, cwd, args):
    env = os.environ.copy()
    env.pop("BACKLOG_CWD", None)
    env.update({"NO_COLOR": "1", "TZ": "UTC", "LC_ALL": "C.UTF-8"})
    return subprocess.run(
        [str(binary), *args], cwd=str(cwd), env=env,
        capture_output=True, text=True, timeout=120,
    )


def cli_json(binary, cwd, args):
    proc = run_bin(binary, cwd, args)
    assert proc.returncode == 0, f"{args} failed ({proc.returncode}): {proc.stderr}"
    return json.loads(proc.stdout)


def scenario(binary):
    cases = []

    def case(case_id, ac, title, fn):
        try:
            fn()
            cases.append({"id": case_id, "ac": ac, "title": title, "status": "PASS"})
        except Exception as exc:  # noqa: BLE001 - receipt records the failure detail
            cases.append({
                "id": case_id, "ac": ac,
                "title": f"{title} [{type(exc).__name__}: {exc}]",
                "status": "FAIL",
            })

    root = make_project("main", [("TASK-1", "Alpha"), ("TASK-2", "Beta"), ("TASK-3", "Gamma")])
    state = {}
    try:
        def preview_input(items):
            path = root / f"preview-{len(list(root.glob('preview-*.json')))}.json"
            path.write_text(json.dumps({"items": items}))
            return str(path)

        def check_preview_no_effects():
            invalid = preview_input([{"taskId": "TASK-1", "edit": {"status": "Nope"}}])
            proc = run_bin(binary, root, [
                "task", "change", "preview", "--actor", "alice", "--input", invalid, "--json",
            ])
            assert proc.returncode != 0, "invalid edit must be refused by preview"
            assert "VALIDATION" in proc.stderr, proc.stderr
            direct = run_bin(binary, root, ["task", "edit", "TASK-1", "--status", "Nope"])
            assert direct.returncode != 0, "invalid status must be refused by edit"
            before = task_text(root, "TASK-1")
            valid = preview_input([{"taskId": "TASK-1", "edit": {"title": "Planned Title"}}])
            preview = cli_json(binary, root, [
                "task", "change", "preview", "--actor", "alice", "--input", valid, "--json",
            ])
            assert preview["capability"] == CAPABILITY
            assert preview["baselineBatchContract"] == BASELINE_BATCH
            token = preview["token"]
            assert token.startswith("hdbprev1-"), token
            item = preview["items"][0]
            assert item["original"] == before
            assert "title: Planned Title" in item["proposed"]
            assert len(item["proposedRevision"]) == 64
            assert task_text(root, "TASK-1") == before, "preview must not write"
            assert not (root / "backlog/.locks").exists(), "preview must not reserve locks/claims"
            state.update({
                "token": token, "original": item["original"], "proposed": item["proposed"],
            })
        case("scenario_preview_no_effects", "AC1",
             "CLI: preview shares validation, reports original/proposed, writes/locks nothing",
             check_preview_no_effects)

        def check_apply_receipt_and_retry():
            applied = cli_json(binary, root, [
                "task", "change", "apply", "--actor", "alice",
                "--token", state["token"], "--batch", "cli-batch", "--json",
            ])
            assert applied["capability"] == CAPABILITY
            assert applied["baselineBatchContract"] == BASELINE_BATCH
            receipt = applied["receipt"]
            assert receipt["confirmed"] == 1, applied
            assert receipt["rejected"] == 0
            entry = receipt["items"][0]
            assert entry["state"] == "confirmed"
            assert entry["receiptId"].startswith("rcpt-"), entry
            assert len(entry["resultingRevision"]) == 64
            assert task_text(root, "TASK-1") == state["proposed"]
            retried = cli_json(binary, root, [
                "task", "change", "apply", "--actor", "alice",
                "--token", state["token"], "--batch", "cli-batch", "--json",
            ])
            retry_receipt = retried["receipt"]
            assert retry_receipt["confirmed"] == 1, retried
            assert retry_receipt["items"][0]["receiptId"] == entry["receiptId"]
            assert task_text(root, "TASK-1") == state["proposed"], "retry must not duplicate"
        case("scenario_apply_receipt_and_retry", "AC1/AC4",
             "CLI: apply confirms with receipt; retry reuses receipt without duplicating",
             check_apply_receipt_and_retry)

        def check_conflict_and_redo():
            before = task_text(root, "TASK-2")
            inp = preview_input([{"taskId": "TASK-2", "edit": {"title": "Proposed Two"}}])
            preview = cli_json(binary, root, [
                "task", "change", "preview", "--actor", "alice", "--input", inp, "--json",
            ])
            token = preview["token"]
            original = preview["items"][0]["original"]
            proposed = preview["items"][0]["proposed"]
            external = task_text(root, "TASK-2").replace("title: Beta", "title: External Two")
            task_path(root, "TASK-2").write_text(external)
            applied = cli_json(binary, root, [
                "task", "change", "apply", "--actor", "alice",
                "--token", token, "--batch", "conflict-batch", "--json",
            ])
            receipt = applied["receipt"]
            assert receipt["confirmed"] == 0 and receipt["rejected"] == 1, applied
            entry = receipt["items"][0]
            assert entry["state"] == "rejected" and entry["code"] == "TASK_CHANGED"
            assert entry.get("receiptId") is None
            conflict = applied["conflicts"][0]
            assert conflict["original"] == original
            assert conflict["proposed"] == proposed
            assert conflict["current"] == external
            assert conflict["preservedCandidate"] is True
            assert conflict["canRedo"] is True
            assert task_text(root, "TASK-2") == external, "conflict must not overwrite"
            draft_text = "\n".join(
                path.read_text() for path in (root / "backlog/.proposals/drafts").glob("*.json")
            )
            assert "Proposed Two" in draft_text, "candidate draft must be preserved"
            viewed = cli_json(binary, root, [
                "task", "change", "view", "--actor", "alice", "--token", token, "--json",
            ])
            assert viewed["items"][0]["conflict"]["current"] == external
            assert viewed["items"][0]["preservedCandidate"] is True
            redone = cli_json(binary, root, [
                "task", "change", "redo", "--actor", "alice", "--token", token, "--json",
            ])
            new_token = redone["token"]
            assert new_token != token and redone["replacesToken"] == token
            assert redone["items"][0]["original"] == external
            assert "title: Proposed Two" in redone["items"][0]["proposed"]
            applied_new = cli_json(binary, root, [
                "task", "change", "apply", "--actor", "alice",
                "--token", new_token, "--batch", "conflict-redo", "--json",
            ])
            assert applied_new["receipt"]["confirmed"] == 1, applied_new
            assert "title: Proposed Two" in task_text(root, "TASK-2")
        case("scenario_conflict_candidate_redo", "AC2",
             "CLI: conflict shows original/proposed/current, preserves candidate, redo applies",
             check_conflict_and_redo)

        def check_token_binding_and_claim():
            before = task_text(root, "TASK-1")
            inp = preview_input([{"taskId": "TASK-1", "edit": {"title": "Bound Change"}}])
            preview = cli_json(binary, root, [
                "task", "change", "preview", "--actor", "alice", "--input", inp, "--json",
            ])
            token = preview["token"]
            stolen = run_bin(binary, root, [
                "task", "change", "apply", "--actor", "bob", "--token", token, "--json",
            ])
            assert stolen.returncode != 0, "bob must not apply alice's token"
            assert "PREVIEW_TOKEN_NOT_TRANSFERABLE" in stolen.stderr, stolen.stderr
            stolen_view = run_bin(binary, root, [
                "task", "change", "view", "--actor", "bob", "--token", token, "--json",
            ])
            assert stolen_view.returncode != 0
            assert "PREVIEW_TOKEN_NOT_TRANSFERABLE" in stolen_view.stderr, stolen_view.stderr
            assert task_text(root, "TASK-1") == before, "stolen token must not write"
            claimed = cli_json(binary, root, [
                "task", "claim", "TASK-1", "--actor", "alice", "--ttl", "3600", "--json",
            ])
            assert claimed["generation"] == 1, claimed
            applied = cli_json(binary, root, [
                "task", "change", "apply", "--actor", "alice",
                "--token", token, "--batch", "claim-batch", "--json",
            ])
            entry = applied["receipt"]["items"][0]
            assert entry["state"] == "rejected" and entry["code"] == "CLAIM_CHANGED", applied
            assert entry.get("receiptId") is None
            assert task_text(root, "TASK-1") == before, "claim change must not write"
        case("scenario_token_binding_claim_revalidation", "AC3",
             "CLI: token not transferable; claim appearing after preview rejects apply",
             check_token_binding_and_claim)

        def check_batch_receipts_and_failure():
            inp = preview_input([
                {"taskId": "TASK-1", "edit": {"title": "Batch One", "commentsAppend": ["batch-note"]}},
                {"taskId": "TASK-2", "edit": {"title": "Batch Two"}},
                {"taskId": "TASK-3", "edit": {"title": "Batch Three"}},
            ])
            preview = cli_json(binary, root, [
                "task", "change", "preview", "--actor", "alice", "--input", inp, "--json",
            ])
            token = preview["token"]
            external2 = task_text(root, "TASK-2").replace("title: Proposed Two", "title: External Again")
            task_path(root, "TASK-2").write_text(external2)
            task_path(root, "TASK-3").unlink()
            applied = cli_json(binary, root, [
                "task", "change", "apply", "--actor", "alice",
                "--token", token, "--batch", "batch-states", "--json",
            ])
            receipt = applied["receipt"]
            assert receipt["confirmed"] == 1, applied
            assert receipt["rejected"] == 1, applied
            assert receipt["failed"] == 1, applied
            assert receipt["indeterminate"] == 0, applied
            states = [(entry["taskId"], entry["state"]) for entry in receipt["items"]]
            assert states == [
                ("TASK-1", "confirmed"), ("TASK-2", "rejected"), ("TASK-3", "failed"),
            ], states
            confirmed = receipt["items"][0]
            receipt_id = confirmed["receiptId"]
            assert receipt_id.startswith("rcpt-")
            assert confirmed["resultingRevision"]
            assert receipt["items"][1]["code"] == "TASK_CHANGED"
            assert receipt["items"][1].get("receiptId") is None
            assert receipt["items"][2]["code"] == "TASK_NOT_FOUND"
            assert receipt["items"][2].get("receiptId") is None
            assert applied["conflicts"][0]["taskId"] == "TASK-2"
            assert applied["conflicts"][0]["current"] == external2
            first_task = task_text(root, "TASK-1")
            assert "title: Batch One" in first_task
            assert first_task.count("batch-note") == 1, first_task
            assert task_text(root, "TASK-2") == external2
            assert not list((root / "backlog/tasks").glob("task-3 - *.md"))
            drafts = "\n".join(
                path.read_text() for path in (root / "backlog/.proposals/drafts").glob("*.json")
            )
            assert "Batch Three" in drafts, "failed candidate must be preserved"
            retried = cli_json(binary, root, [
                "task", "change", "apply", "--actor", "alice",
                "--token", token, "--batch", "batch-states", "--json",
            ])
            retry_receipt = retried["receipt"]
            assert retry_receipt["confirmed"] == 1 and retry_receipt["rejected"] == 1
            assert retry_receipt["failed"] == 1
            assert retry_receipt["items"][0]["receiptId"] == receipt_id
            assert task_text(root, "TASK-1").count("batch-note") == 1
        case("scenario_batch_receipts_failure", "AC4",
             "CLI: batch reports confirmed/rejected/failed per item; retry reuses confirmed; failure keeps candidate",
             check_batch_receipts_and_failure)
    finally:
        shutil.rmtree(root, ignore_errors=True)

    baseline_root = make_project("baseline", [("TASK-1", "Alpha"), ("TASK-2", "Beta")])
    try:
        def check_baseline_batch():
            proc = run_bin(binary, baseline_root, [
                "task", "edit", "TASK-1", "TASK-2", "--status", "Done",
            ])
            assert proc.returncode == 0, proc.stderr
            assert "status: Done" in task_text(baseline_root, "TASK-1")
            assert "status: Done" in task_text(baseline_root, "TASK-2")
            inp = baseline_root / "preview.json"
            inp.write_text(json.dumps({
                "items": [{"taskId": "TASK-1", "edit": {"status": "In Progress"}}]
            }))
            preview = cli_json(binary, baseline_root, [
                "task", "change", "preview", "--actor", "alice",
                "--input", str(inp), "--json",
            ])
            assert preview["capability"] == CAPABILITY
            assert preview["baselineBatchContract"] == BASELINE_BATCH
        case("scenario_baseline_batch_contract", "AC5",
             "CLI: Backlog batch edit contract unchanged; Hodei capability identified additively",
             check_baseline_batch)
    finally:
        shutil.rmtree(baseline_root, ignore_errors=True)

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
        cases.append({
            "id": "scenario_binary", "ac": "AC1",
            "title": "built binary missing; E2E scenarios NOT_RUN",
            "status": "NOT_RUN",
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
        "task": "HDB-34",
        "milestone": "AG-04",
        "generatedAt": finished,
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "limits": [
            "Sin CRDT ni edicion concurrente caracter a caracter: la propuesta parte de una revision fijada y un conflicto obliga a releer y rehacer.",
            "Un diff no concede permisos: preview y apply exigen la misma autoridad de escritura sobre cada tarea y el perfil alojado falla cerrado sin servicio de claims.",
            "Sin transaccion distribuida ni rollback global de commits entre repos: cada elemento reporta su recibo y los confirmados no se reproducen al reintentar.",
            "El sidecar .proposals vive junto al backlog; en el perfil alojado se confina al root canonico y se rechaza un symlink escapado.",
            "El contrato batch del perfil Backlog permanece sin cambios; preview, conflicto y recibos son capacidad Hodei identificada por hodei-boards/change-proposal@1.",
            "La UI Hodei de revision es HTML con JS externo self-hosted y sin innerHTML; el bundle React upstream no se modifica.",
            "La reconciliacion por identidad usa recibos y operaciones del sidecar; no sustituye la durabilidad de un journal externo al proyecto.",
        ],
    }
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")

    overall_fail = any(case["status"] != "PASS" for case in cases)
    for case in cases:
        print(f"{case['status']:8} {case['ac']:10} {case['id']}")
    print(f"receipt: {EVIDENCE}")
    print(f"verdicts: {acs}")
    return 1 if overall_fail else 0


if __name__ == "__main__":
    sys.exit(main())
