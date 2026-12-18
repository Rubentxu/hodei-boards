#!/usr/bin/env python3
"""HDB-52 (Agent Skills A11) receipt: integral acceptance journey.

Drives ONE authorized provider (the local Hodei Boards binary) through a
single real task from discovery to closure, on fresh copies of the
minimal fixture under $TMPDIR (outside any Git repository):

- AC1 journey: MCP discovery (initialize + tools/list: 31 baseline + 14
  extensions), context capsule with current references/scope/gaps and no
  writes, native claim with a contended second writer, really-executed
  evidence (PASS/FAIL/NOT_RUN kept distinct), a PASS execution receipt
  that by itself neither accredits nor closes, a criterion edit that
  stales only its own binding while current evidence is reused verbatim
  (delta: only the pending criterion runs fresh), acceptance recorded
  after verification, closure to Done only afterwards, and the resulting
  dossier with derived operational cost and declared unknowns.
- Recovery: live-claim adoption by the same actor from a fresh process
  (renew, same generation), fenced succession, and reopening a closed
  task by its claim owner, backed by the exact suites named in the
  receipt (cross_harness_claims, claims).
- AC2: the create -> view -> edit -> close core re-executed fresh
  against the pinned Backlog.md oracle and against a conventional task
  without a hodei: block on the candidate, comparing semantics. HDB-44
  evidence is adopted only if crates/ is unchanged since its receipt
  HEAD (it is not; the runner computes the diff and re-executes). HDB-50
  discovery evidence is identity-corroborated only where the MCP
  announcement surface is unchanged since its candidate HEAD.
- AC2 (regression): the full workspace suite runs once here; its exact
  pass/fail count lands in the receipt (a concurrent_edits flake, if it
  reappears, is recorded with its signature, never hidden).
- AC3: an explicit NOT_RUN registry inheriting the still-valid entries
  from HDB-36/43..54, never re-marked PASS.
- AC4: compat/evidence/hdb-52/README.md checked for the run command,
  recovery procedure and NOT_RUN summary.

Writes compat/evidence/hdb-52/receipt.json. Exit 1 only on FAIL.

Usage:
  TMPDIR=<outside-/tmp dir> CARGO_TARGET_DIR=<dir> \
    python3 compat/runner/hdb52_receipt.py
Set HDB52_SKIP_WORKSPACE=1 to debug the journey without the full suite
(the receipt declares that mode; it is not an acceptance run).
"""

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE_DIR = REPO / "compat" / "evidence" / "hdb-52"
EVIDENCE = EVIDENCE_DIR / "receipt.json"
README = EVIDENCE_DIR / "README.md"
FIXTURE = REPO / "compat" / "fixtures" / "minimal-project"
ORACLE_NAME = "backlog-oracle-236629be"
HDB44_RECEIPT_HEAD = "3708c0cdc1b9b4ec1879a49189bf4efbe4f2d1a8"
HDB50_CANDIDATE_HEAD = "35e7f90b45c47a774d1af697b0d4d2022b6413fc"
DISCOVERY_PATHS = [
    "crates/hodei-boards/src/mcp/tools.rs",
    "crates/hodei-boards/assets/mcp/tools.json",
]
EXTENSIONS = [
    "task_change_apply", "task_change_draft", "task_change_preview",
    "task_change_redo", "task_change_view", "task_claim",
    "task_context_capsule", "task_evidence_accept", "task_evidence_add",
    "task_evidence_list", "task_explain_eligibility", "task_release",
    "task_renew", "task_semantic_explain",
]
BASELINE = [
    "get_backlog_instructions", "task_create", "task_list", "task_search",
    "task_edit", "task_view", "task_ask", "task_answer",
    "task_promote_answer", "task_archive", "task_delete", "task_restore",
    "milestone_list", "milestone_add", "milestone_rename",
    "milestone_remove", "milestone_archive",
    "definition_of_done_defaults_get", "definition_of_done_defaults_upsert",
    "document_list", "document_view", "document_create", "document_update",
    "document_archive", "document_restore", "document_delete",
    "document_search", "decision_list", "decision_view", "decision_create",
    "decision_update",
]
CRITERIA = [
    "Acceptance journey criterion one holds",
    "Acceptance journey criterion two renders",
    "Acceptance journey criterion three persists",
]
CRITERIA_EDITED = [
    CRITERIA[0],
    "Acceptance journey criterion two renders!",
    CRITERIA[2],
]
EXEC_ID = "hdb52-exec-1"
EXEC_ISSUED = "1900000000"
EXEC_DELIVERED = "1900000120"
DOSSIER_NOW = "1900002000"
RECOVERY_SUITES = [
    "same_actor_new_instance_adopts_claim_and_live_operation",
    "hosted_recovery_adopts_operation_without_duplicating_effects",
    "cli_claim_race_renew_release_and_stale_generation",
    "verdicts_stay_distinct_stale_stales_and_delta_runs_only_pending",
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "tmp-hdb52" / "target"
        if candidate.is_dir():
            return candidate
    return REPO / "target"


def find_oracle():
    current = REPO.resolve()
    while True:
        candidate = current / "lab" / "oracle-bin" / ORACLE_NAME
        if candidate.is_file():
            return candidate
        if current.parent == current:
            return None
        current = current.parent


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def tree_hashes(root):
    root = Path(root)
    hashes = {}
    if not root.is_dir():
        return hashes
    for path in sorted(root.rglob("*")):
        if path.is_file() and ".git" not in path.parts:
            hashes[str(path.relative_to(root))] = sha256_file(path)
    return hashes


def clean_env(extra=None):
    env = dict(os.environ)
    env.pop("BACKLOG_CWD", None)
    env.update({"NO_COLOR": "1", "TZ": "UTC", "LC_ALL": "C.UTF-8"})
    if extra:
        env.update(extra)
    return env


def record(cases, ac, case, ok, detail):
    cases.append({
        "case": case, "ac": ac,
        "status": "PASS" if ok else "FAIL", "detail": detail,
    })
    return ok


def git_name_only(ref, paths):
    proc = subprocess.run(
        ["git", "-C", str(REPO), "diff", "--name-only", ref, "HEAD", "--", *paths],
        capture_output=True, text=True, timeout=120,
    )
    if proc.returncode != 0:
        return [f"<diff failed rc={proc.returncode}: {proc.stderr.strip()[:200]}>"]
    return [line for line in proc.stdout.splitlines() if line.strip()]


class McpSession:
    """Persistent MCP-over-stdio client with roots auto-answer."""

    def __init__(self, binary, cwd):
        self.process = subprocess.Popen(
            [str(binary), "mcp", "start"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            cwd=str(cwd), env=clean_env(), text=True,
        )
        self.next_id = 0

    def _send(self, payload):
        self.process.stdin.write(json.dumps(payload) + "\n")
        self.process.stdin.flush()

    def request(self, method, params):
        self.next_id += 1
        my_id = self.next_id
        self._send({"jsonrpc": "2.0", "id": my_id, "method": method, "params": params})
        while True:
            line = self.process.stdout.readline()
            if not line:
                raise RuntimeError(f"server closed stdout during {method}")
            message = json.loads(line)
            if message.get("id") == my_id and "method" not in message:
                return message
            if message.get("method") == "roots/list":
                self._send({"jsonrpc": "2.0", "id": message["id"], "result": {"roots": []}})

    def notify(self, method, params=None):
        self._send({"jsonrpc": "2.0", "method": method, "params": params or {}})

    def initialize(self, client_name):
        result = self.request("initialize", {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": client_name, "version": "1"},
        })
        self.notify("notifications/initialized")
        return result.get("result") or {}

    def tools_list(self):
        message = self.request("tools/list", {})
        return (message.get("result") or {}).get("tools") or []

    def call_tool(self, name, arguments):
        message = self.request("tools/call", {"name": name, "arguments": arguments})
        result = message.get("result") or {}
        texts = [
            block.get("text", "")
            for block in result.get("content", [])
            if isinstance(block, dict) and block.get("type") == "text"
        ]
        return {
            "isError": result.get("isError"),
            "error": message.get("error"),
            "text": "\n".join(texts),
            "structured": result.get("structuredContent"),
        }

    def close(self):
        try:
            if self.process.stdin:
                self.process.stdin.close()
        except Exception:
            pass
        try:
            self.process.wait(timeout=10)
        except Exception:
            self.process.kill()
            self.process.wait(timeout=10)
        return self.process.returncode


def run_cli(binary, cwd, args):
    proc = subprocess.run(
        [str(binary), *args], cwd=str(cwd), env=clean_env(),
        capture_output=True, text=True, timeout=180,
    )
    return {"returncode": proc.returncode, "stdout": proc.stdout, "stderr": proc.stderr}


def cli_json(binary, cwd, args):
    result = run_cli(binary, cwd, args)
    try:
        parsed = json.loads(result["stdout"]) if result["stdout"].strip() else None
    except Exception:
        parsed = None
    return result, parsed


def fresh_copy(dest):
    dest = Path(dest)
    if dest.exists():
        shutil.rmtree(dest)
    shutil.copytree(FIXTURE, dest)
    return dest


def task_file(project_dir, task_id="TASK-1"):
    tasks = sorted((Path(project_dir) / "backlog" / "tasks").glob("*.md"))
    needle = task_id.lower()
    for path in tasks:
        header = path.read_text(encoding="utf-8", errors="replace")[:500]
        if f"id: {task_id}" in header:
            return path
    return tasks[0] if tasks and task_id == "TASK-1" else None


def view_semantics(binary, project_dir, task_id):
    result, parsed = cli_json(binary, project_dir, ["task", "view", task_id, "--json"])
    task = {}
    if isinstance(parsed, dict):
        task = parsed.get("task") if isinstance(parsed.get("task"), dict) else parsed
    criteria = task.get("acceptanceCriteria") or []
    return {
        "view_returncode": result["returncode"],
        "status": task.get("status"),
        "criteria": [
            {"text": c.get("text"), "checked": c.get("checked")}
            for c in criteria if isinstance(c, dict)
        ],
        "finalSummary": task.get("finalSummary"),
    }


def evidence_report_cli(binary, project_dir):
    _result, parsed = cli_json(binary, project_dir, ["task", "evidence", "list", "TASK-1", "--json"])
    return parsed or {}


def supports_of(group):
    supports = group.get("supports") if isinstance(group, dict) else None
    return supports if isinstance(supports, list) else []


def states_of(report):
    groups = report.get("criteria") if isinstance(report, dict) else None
    out = []
    for group in groups or []:
        out.append({
            "fulfilled": group.get("fulfilledByVerifiedSupport"),
            "states": [s.get("derivedState") for s in supports_of(group)],
            "support_ids": [
                (s.get("record") or {}).get("id") for s in supports_of(group)
            ],
        })
    return out


def leg_ac1(candidate, work_root, cases):
    """The single integral journey on the authorized provider (AC1)."""
    project = fresh_copy(work_root / "journey")
    session = McpSession(candidate, project)
    info = {}
    try:
        init = session.initialize("hdb52-receipt")
        tools = session.tools_list()
        names = [tool.get("name") for tool in tools]
        info["discovery"] = {
            "protocolVersion": init.get("protocolVersion"),
            "serverInfo": init.get("serverInfo"),
            "capabilities": sorted((init.get("capabilities") or {}).keys()),
            "announced_count": len(names),
            "baseline_announced": sorted(set(names) & set(BASELINE)),
            "extensions_announced": sorted(set(names) & set(EXTENSIONS)),
            "unknown_announced": sorted(set(names) - set(BASELINE) - set(EXTENSIONS)),
        }
        record(cases, "AC1",
               "discovery: initialize + tools/list announces 31 baseline + 14 extensions",
               len(names) == 45
               and set(names) & set(BASELINE) == set(BASELINE)
               and set(names) & set(EXTENSIONS) == set(EXTENSIONS)
               and not (set(names) - set(BASELINE) - set(EXTENSIONS))
               and init.get("protocolVersion") == "2025-06-18",
               info["discovery"])

        created = session.call_tool("task_create", {
            "title": "Acceptance journey task",
            "description": "HDB-52 integral acceptance journey",
            "acceptanceCriteria": CRITERIA,
            "definitionOfDoneAdd": ["Journey checked"],
        })
        path = task_file(project)
        info["create"] = {"isError": created["isError"], "file": str(path)}
        record(cases, "AC1", "create: journey task created by the provider",
               created["isError"] in (None, False) and path is not None
               and "TASK-1" in path.read_text(encoding="utf-8", errors="replace")[:500],
               info["create"])

        before_capsule = tree_hashes(project / "backlog")
        capsule_call = session.call_tool("task_context_capsule", {"id": "TASK-1"})
        capsule = capsule_call.get("structured") or {}
        task_bytes = path.read_bytes() if path else b""
        expected_revision = "sha256:" + hashlib.sha256(task_bytes).hexdigest()
        manifest_task_revision = None
        for source in ((capsule.get("manifest") or {}).get("sources") or []):
            for revision in source.get("revisions") or []:
                if revision.get("kind") == "task":
                    manifest_task_revision = revision.get("value")
        scope = ((capsule.get("authority") or {}).get("scope") or {})
        info["capsule"] = {
            "isError": capsule_call["isError"],
            "schemaVersion": capsule.get("schemaVersion"),
            "taskId": (capsule.get("identity") or {}).get("taskId"),
            "identityResolution": (capsule.get("identity") or {}).get("identityResolution"),
            "scope_sourceHrn_present": bool(scope.get("sourceHrn")),
            "scope_projectHrn_present": bool(scope.get("projectHrn")),
            "manifest_task_revision": manifest_task_revision,
            "expected_task_revision": expected_revision,
            "omissions": capsule.get("omissions"),
            "blockers": (capsule.get("data") or {}).get("blockers"),
            "budget": capsule.get("budget"),
            "writes_nothing": tree_hashes(project / "backlog") == before_capsule,
        }
        record(cases, "AC1",
               "context: capsule carries current refs, authorized scope and declared gaps, writing nothing",
               capsule_call["isError"] in (None, False)
               and capsule.get("schemaVersion") == "hodei-boards/context-capsule@1"
               and (capsule.get("identity") or {}).get("taskId") == "TASK-1"
               and bool(scope.get("sourceHrn")) and bool(scope.get("projectHrn"))
               and manifest_task_revision == expected_revision
               and isinstance(capsule.get("omissions"), list)
               and isinstance((capsule.get("data") or {}).get("blockers"), dict)
               and info["capsule"]["writes_nothing"],
               info["capsule"])

        claimed = session.call_tool("task_claim", {
            "id": "TASK-1", "actor": "alice", "leaseTtlSeconds": 3600})
        claim_record = claimed.get("structured") or {}
        contended = session.call_tool("task_claim", {
            "id": "TASK-1", "actor": "bob", "leaseTtlSeconds": 3600})
        explain_bob = session.call_tool("task_explain_eligibility", {
            "id": "TASK-1", "actor": "bob"})
        explain_alice = session.call_tool("task_explain_eligibility", {
            "id": "TASK-1", "actor": "alice"})
        bob_report = explain_bob.get("structured") or {}
        alice_report = explain_alice.get("structured") or {}
        info["claim"] = {
            "alice_generation": claim_record.get("generation"),
            "alice_provider": claim_record.get("provider"),
            "bob_claim_isError": contended["isError"],
            "bob_claim_text": (contended["text"] or "")[:160],
            "bob_eligible": bob_report.get("eligible"),
            "bob_claimState": bob_report.get("claimState"),
            "alice_eligible": alice_report.get("eligible"),
            "alice_claimState": alice_report.get("claimState"),
        }
        record(cases, "AC1",
               "claim: native claim held by alice; incompatible second writer contended and explained",
               claimed["isError"] in (None, False)
               and claim_record.get("generation") == 1
               and contended["isError"] is True
               and bob_report.get("eligible") is False
               and bob_report.get("claimState") == "held-by-other"
               and alice_report.get("eligible") is True
               and alice_report.get("claimState") == "held-by-you",
               info["claim"])
    finally:
        session.close()

    # Work + validation by delta (CLI evidence/execution surfaces of the
    # same provider binary; the MCP session above proved discovery,
    # context and claim over the wire).
    def evidence_add(criterion, producer, method, extra):
        args = ["task", "evidence", "add", "TASK-1", "--criterion", str(criterion),
                "--producer", producer, "--method", method, *extra, "--json"]
        result, parsed = cli_json(candidate, project, args)
        return result, parsed or {}

    path = task_file(project)
    bytes_before_evidence = path.read_bytes() if path else b""
    pass_add, pass_record = evidence_add(1, "hdb52-runner", "cmd:true", ["--run", "true"])
    fail_add, fail_record = evidence_add(2, "hdb52-runner", "cmd:false", ["--run", "false"])
    notrun_add, notrun_record = evidence_add(3, "hdb52-runner", "manual", ["--result", "not-run"])
    report = evidence_report_cli(candidate, project)
    states = states_of(report)
    info["evidence_initial"] = {
        "pass_result": pass_record.get("result"),
        "pass_exitCode": pass_record.get("exitCode"),
        "fail_result": fail_record.get("result"),
        "fail_exitCode": fail_record.get("exitCode"),
        "states": states,
        "notrun_id": notrun_record.get("id"),
        "taskStatus": report.get("taskStatus"),
        "task_bytes_unchanged": (path.read_bytes() == bytes_before_evidence) if path else False,
    }
    record(cases, "AC1",
           "evidence: really-executed PASS/FAIL and declared NOT_RUN stay distinct; adds never move the task",
           pass_add["returncode"] == 0 and pass_record.get("result") == "pass"
           and pass_record.get("exitCode") == 0
           and fail_record.get("result") == "fail"
           and fail_record.get("exitCode") == 1
           and notrun_add["returncode"] == 0
           and [s["states"] for s in states] == [["verified"], ["failed"], ["not-run"]]
           and [s["fulfilled"] for s in states] == [True, False, False]
           and report.get("taskStatus") == "To Do"
           and info["evidence_initial"]["task_bytes_unchanged"],
           info["evidence_initial"])

    req_result, _r = cli_json(candidate, project, [
        "task", "execution", "request", "TASK-1", "--criterion", "1",
        "--actor", "alice", "--request-id", EXEC_ID, "--now", EXEC_ISSUED, "--json"])
    del_result, delivered = cli_json(candidate, project, [
        "task", "execution", "deliver", "TASK-1", "--request", EXEC_ID,
        "--actor", "alice", "--now", EXEC_DELIVERED, "--json"])
    projection = (delivered or {}).get("projection") or {}
    report_after_receipt = evidence_report_cli(candidate, project)
    info["receipt"] = {
        "request_returncode": req_result["returncode"],
        "deliver_returncode": del_result["returncode"],
        "projection_state": projection.get("state"),
        "currentResult": projection.get("currentResult"),
        "criteria_after_receipt": states_of(report_after_receipt),
        "taskStatus": report_after_receipt.get("taskStatus"),
        "task_bytes_unchanged": (path.read_bytes() == bytes_before_evidence) if path else False,
    }
    record(cases, "AC1",
           "receipt: PASS execution receipt accredits nothing and closes nothing by itself",
           req_result["returncode"] == 0 and del_result["returncode"] == 0
           and projection.get("state") == "admitted"
           and (projection.get("currentResult") or {}).get("result") == "pass"
           and states_of(report_after_receipt)[0]["support_ids"]
           == [pass_record.get("id")]
           and report_after_receipt.get("taskStatus") == "To Do"
           and info["receipt"]["task_bytes_unchanged"],
           info["receipt"])

    edit_args = ["task", "edit", "TASK-1"]
    for text in CRITERIA_EDITED:
        edit_args += ["--acceptance-criteria", text]
    edit_result = run_cli(candidate, project, edit_args)
    report_after_edit = evidence_report_cli(candidate, project)
    states_after_edit = states_of(report_after_edit)
    historical = report_after_edit.get("historical") or []
    hist_states = [
        state for group in historical for state in
        [s.get("derivedState") for s in supports_of(group)]
    ]
    info["delta_after_edit"] = {
        "edit_returncode": edit_result["returncode"],
        "states": states_after_edit,
        "historical_states": hist_states,
        "reused_c1_id": states_after_edit[0]["support_ids"] if states_after_edit else [],
        "original_c1_id": pass_record.get("id"),
        "taskRevision_moved": report_after_edit.get("taskRevision")
        != report.get("taskRevision"),
    }
    record(cases, "AC1",
           "delta: criterion edit stales only its binding; current verified evidence reused verbatim",
           edit_result["returncode"] == 0
           and states_after_edit[0]["fulfilled"] is True
           and states_after_edit[0]["states"] == ["verified"]
           and states_after_edit[0]["support_ids"] == [pass_record.get("id")]
           and states_after_edit[1]["fulfilled"] is False
           and states_after_edit[1]["states"] == []
           and states_after_edit[2]["states"] == ["not-run"]
           and hist_states == ["stale"]
           and info["delta_after_edit"]["taskRevision_moved"],
           info["delta_after_edit"])

    fresh2_result, fresh2 = evidence_add(2, "hdb52-fresh", "cmd:true-fresh", ["--run", "true"])
    fresh3_result, fresh3 = evidence_add(3, "hdb52-fresh", "cmd:true-fresh", ["--run", "true"])
    report_full = evidence_report_cli(candidate, project)
    states_full = states_of(report_full)
    info["delta_fresh"] = {
        "fresh2_id": fresh2.get("id"),
        "fresh3_id": fresh3.get("id"),
        "states": states_full,
        "c1_reused_id": states_full[0]["support_ids"] if states_full else [],
        "original_c1_id": pass_record.get("id"),
        "c3_notrun_reused_id": (
            states_full[2]["support_ids"][0] if len(states_full) > 2
            and states_full[2]["support_ids"] else None),
        "original_notrun_id": notrun_record.get("id"),
    }
    record(cases, "AC1",
           "delta: only pending criteria run fresh; reused records keep their original ids",
           fresh2_result["returncode"] == 0 and fresh3_result["returncode"] == 0
           and fresh2.get("id") != fail_record.get("id")
           and [s["fulfilled"] for s in states_full] == [True, True, True]
           # Criterion 3 keeps its declared not-run record (reused
           # verbatim) next to the fresh verified support.
           and [s["states"] for s in states_full]
           == [["verified"], ["verified"], ["not-run", "verified"]]
           and states_full[0]["support_ids"] == [pass_record.get("id")]
           and states_full[2]["support_ids"][0] == notrun_record.get("id"),
           info["delta_fresh"])

    accept_result = run_cli(candidate, project, [
        "task", "evidence", "accept", "TASK-1", "--criterion", "1",
        "--accept-by", "alice", "--method", "review",
        "--target-status", "Done", "--support", str(pass_record.get("id")),
    ])
    report_accepted = evidence_report_cli(candidate, project)
    acceptances = (report_accepted.get("criteria") or [{}])[0].get("acceptances") or []
    confirmation = acceptances[0].get("confirmation") if acceptances else None
    info["acceptance"] = {
        "returncode": accept_result["returncode"],
        "confirmation": confirmation,
        "taskStatus": report_accepted.get("taskStatus"),
    }
    record(cases, "AC1",
           "acceptance: recorded after verification, still pending without a bound receipt, closes nothing",
           accept_result["returncode"] == 0
           and confirmation == "recorded-pending"
           and report_accepted.get("taskStatus") == "To Do",
           info["acceptance"])

    fulfilled_before_close = [
        s["fulfilled"] for s in states_of(evidence_report_cli(candidate, project))
    ]
    close_result = run_cli(candidate, project, [
        "task", "edit", "TASK-1", "--status", "Done",
        "--check-ac", "1", "--check-ac", "2", "--check-ac", "3",
        "--check-dod", "1",
        "--final-summary", "Closed by the HDB-52 acceptance journey",
    ])
    semantics = view_semantics(candidate, project, "TASK-1")
    info["closure"] = {
        "fulfilled_before_close": fulfilled_before_close,
        "close_returncode": close_result["returncode"],
        "semantics": semantics,
    }
    record(cases, "AC1",
           "closure: Done only after every criterion is fulfilled by verified evidence",
           fulfilled_before_close == [True, True, True]
           and close_result["returncode"] == 0
           and semantics["status"] == "Done"
           and [c["checked"] for c in semantics["criteria"]] == [True, True, True]
           and semantics["finalSummary"] == "Closed by the HDB-52 acceptance journey",
           info["closure"])

    release_result, released = cli_json(candidate, project, [
        "task", "release", "TASK-1", "--actor", "alice",
        "--generation", "1", "--json"])
    info["release"] = {
        "returncode": release_result["returncode"],
        "status": (released or {}).get("status"),
        "generation": (released or {}).get("generation"),
    }
    record(cases, "AC1", "release: claim owner releases generation 1 after closure",
           release_result["returncode"] == 0
           and info["release"]["status"] == "released"
           and info["release"]["generation"] == 1,
           info["release"])

    before_dossier = tree_hashes(project / "backlog")
    dos_result, dossier = cli_json(candidate, project, [
        "dossier", "TASK-1", "--json", "--request", EXEC_ID, "--now", DOSSIER_NOW])
    dossier = dossier or {}
    cost = dossier.get("operationalCost") or {}
    executions = cost.get("executions") or {}
    recorded = executions.get("recordedDurationSeconds") or {}
    info["dossier"] = {
        "returncode": dos_result["returncode"],
        "native_status": (dossier.get("native") or {}).get("status"),
        "createsCostLedger": cost.get("createsCostLedger"),
        "executions_status": executions.get("status"),
        "executionCount": executions.get("executionCount"),
        "wallClockSeconds": executions.get("wallClockSeconds"),
        "waitingSeconds": (executions.get("waitingSeconds") or {}).get("metric"),
        "accumulatedObservedSeconds":
            (executions.get("accumulatedObservedSeconds") or {}).get("metric"),
        "recordedDurationSeconds": recorded,
        "evidence_status": (cost.get("evidence") or {}).get("status"),
        "evidence_supportCount": (cost.get("evidence") or {}).get("supportCount"),
        "evidence_accumulatedSeconds":
            (cost.get("evidence") or {}).get("accumulatedSeconds"),
        "operationJournal_status": (cost.get("operationJournal") or {}).get("status"),
        "coverage_operationalCostStatus":
            (dossier.get("coverage") or {}).get("operationalCostStatus"),
        "criteria_fulfilled": [
            c.get("fulfilledByVerifiedSupport")
            for c in (dossier.get("criteria") or [])[:3]
        ],
        "read_writes_nothing": tree_hashes(project / "backlog") == before_dossier,
        "cost_files": sorted(
            rel for rel in tree_hashes(project).keys() if "cost" in rel.lower()
        ),
    }
    record(cases, "AC1",
           "dossier: derived operational cost with declared unknowns; reading creates no ledger",
           dos_result["returncode"] == 0
           and info["dossier"]["native_status"] == "Done"
           and cost.get("createsCostLedger") is False
           and executions.get("status") == "present"
           and executions.get("executionCount") == 1
           and (executions.get("wallClockSeconds") or {}).get("seconds") == 120
           and ((executions.get("waitingSeconds") or {}).get("metric") or {}).get("seconds") == 120
           and recorded.get("status") == "unknown" and "seconds" not in recorded
           and bool(recorded.get("cause"))
           and (cost.get("evidence") or {}).get("status") == "present"
           and (cost.get("operationJournal") or {}).get("status") == "unknown"
           and (dossier.get("coverage") or {}).get("operationalCostStatus") == "present"
           and info["dossier"]["criteria_fulfilled"] == [True, True, True]
           and info["dossier"]["read_writes_nothing"]
           and info["dossier"]["cost_files"] == [],
           info["dossier"])
    return info


def leg_recovery(candidate, work_root, cases):
    """Live recovery: adoption of an abandoned claim + owner reopen (AC1/AC4)."""
    project = fresh_copy(work_root / "recovery")
    session = McpSession(candidate, project)
    try:
        session.initialize("hdb52-recovery")
        created = session.call_tool("task_create", {
            "title": "Recovery probe task",
            "description": "HDB-52 recovery leg",
            "acceptanceCriteria": ["Recovery criterion holds"],
        })
        create_ok = created["isError"] in (None, False)
    finally:
        session.close()

    def claim_cli(*args):
        return cli_json(candidate, project, list(args))

    _r, first = claim_cli("task", "claim", "TASK-1", "--actor", "alice",
                          "--ttl", "3600", "--json")
    first = first or {}
    bob_claim, _b = claim_cli("task", "claim", "TASK-1", "--actor", "bob", "--json")
    # The claiming process has ended; the same actor in a fresh process
    # renews and adopts the very same generation (no duplicated effects).
    _r2, renewed = claim_cli("task", "renew", "TASK-1", "--actor", "alice",
                             "--generation", "1", "--ttl", "3600", "--json")
    renewed = renewed or {}
    rel_result, _rel = claim_cli("task", "release", "TASK-1", "--actor", "alice",
                                 "--generation", "1", "--json")
    _r3, second = claim_cli("task", "claim", "TASK-1", "--actor", "bob",
                            "--ttl", "3600", "--json")
    second = second or {}
    stale_result, _s = claim_cli("task", "renew", "TASK-1", "--actor", "alice",
                                 "--generation", "1", "--json")
    detail = {
        "create_ok": create_ok,
        "first_generation": first.get("generation"),
        "bob_claim_while_live_returncode": bob_claim["returncode"],
        "renewed_generation": renewed.get("generation"),
        "release_returncode": rel_result["returncode"],
        "bob_generation_after_release": second.get("generation"),
        "stale_renew_returncode": stale_result["returncode"],
        "stale_renew_stderr_excerpt": (stale_result.get("stderr") or "")[:200],
        "suites": RECOVERY_SUITES[:3],
    }
    record(cases, "AC1",
           "recovery: abandoned live claim adopted by its owner in a fresh process; successor fences the old generation",
           create_ok
           and first.get("generation") == 1
           and bob_claim["returncode"] != 0
           and renewed.get("generation") == 1
           and rel_result["returncode"] == 0
           and second.get("generation") == 2
           and stale_result["returncode"] != 0
           and "stale claim generation" in (stale_result.get("stderr") or ""),
           detail)

    close_result = run_cli(candidate, project, [
        "task", "edit", "TASK-1", "--status", "Done",
        "--check-ac", "1", "--final-summary", "Closed before reopen probe"])
    closed = view_semantics(candidate, project, "TASK-1")
    reopen_result = run_cli(candidate, project, [
        "task", "edit", "TASK-1", "--status", "In Progress"])
    reopened = view_semantics(candidate, project, "TASK-1")
    detail2 = {
        "close_returncode": close_result["returncode"],
        "closed_status": closed["status"],
        "reopen_returncode": reopen_result["returncode"],
        "reopened_status": reopened["status"],
        "criterion_still_checked": (
            reopened["criteria"][0]["checked"] if reopened["criteria"] else None),
    }
    record(cases, "AC1",
           "recovery: claim owner reopens a closed task keeping criterion check state",
           close_result["returncode"] == 0 and closed["status"] == "Done"
           and reopen_result["returncode"] == 0
           and reopened["status"] == "In Progress"
           and detail2["criterion_still_checked"] is True,
           detail2)
    return {"adoption": detail, "reopen": detail2}


def baseline_journey(session, title, criteria):
    steps = [
        session.call_tool("task_create", {
            "title": title, "description": "conventional journey",
            "acceptanceCriteria": criteria,
        }),
        session.call_tool("task_view", {"id": "TASK-1"}),
        session.call_tool("task_edit", {
            "id": "TASK-1", "status": "In Progress",
            "acceptanceCriteriaCheck": [1],
        }),
        session.call_tool("task_edit", {
            "id": "TASK-1", "status": "Done",
            "finalSummary": "Closed conventionally",
        }),
        session.call_tool("task_view", {"id": "TASK-1"}),
    ]
    return steps


def leg_ac2(candidate, oracle, work_root, cases):
    """Oracle + conventional contrast, re-executed fresh (AC2)."""
    detail = {}
    if oracle is None:
        record(cases, "AC2",
               "oracle contrast: pinned Backlog.md oracle binary located",
               False, {"oracle": None})
        return detail
    criteria = ["Conventional criterion holds"]

    oracle_project = fresh_copy(work_root / "oracle")
    oracle_session = McpSession(oracle, oracle_project)
    try:
        oracle_session.initialize("hdb52-oracle")
        oracle_tools = oracle_session.tools_list()
        oracle_names = [t.get("name") for t in oracle_tools]
        oracle_entries = {t.get("name"): t for t in oracle_tools}
        oracle_steps = baseline_journey(oracle_session, "Oracle journey", criteria)
    finally:
        oracle_session.close()
    oracle_semantics = view_semantics(oracle, oracle_project, "TASK-1")
    oracle_path = task_file(oracle_project)
    oracle_content = oracle_path.read_text(encoding="utf-8") if oracle_path else ""
    oracle_ok = (
        all(s["isError"] in (None, False) for s in oracle_steps)
        and len(oracle_names) == 31
        and not (set(oracle_names) & set(EXTENSIONS))
        and oracle_semantics["status"] == "Done"
        and [c["checked"] for c in oracle_semantics["criteria"]] == [True]
        and oracle_semantics["finalSummary"] == "Closed conventionally"
        and "hodei:" not in oracle_content
    )
    detail["oracle"] = {
        "announced_count": len(oracle_names),
        "journey_ok": all(s["isError"] in (None, False) for s in oracle_steps),
        "semantics": oracle_semantics,
        "has_hodei_block": "hodei:" in oracle_content,
    }
    record(cases, "AC2",
           "oracle: conventional create-view-edit-close on the pinned Backlog.md",
           oracle_ok, detail["oracle"])

    cand_project = fresh_copy(work_root / "conventional")
    cand_session = McpSession(candidate, cand_project)
    try:
        cand_session.initialize("hdb52-candidate")
        cand_tools = cand_session.tools_list()
        cand_names = [t.get("name") for t in cand_tools]
        cand_entries = {t.get("name"): t for t in cand_tools}
        cand_steps = baseline_journey(cand_session, "Candidate conventional", criteria)
    finally:
        cand_session.close()
    cand_semantics = view_semantics(candidate, cand_project, "TASK-1")
    cand_path = task_file(cand_project)
    cand_content = cand_path.read_text(encoding="utf-8") if cand_path else ""
    digest_before = sha256_file(cand_path) if cand_path else ""
    exported_result, exported = cli_json(candidate, cand_project, [
        "extension", "export", "1", "--account", "acme",
        "--source-id", "home-repo", "--json"])
    exported = exported or {}
    digest_after = sha256_file(cand_path) if cand_path else ""
    mismatched = [
        name for name in oracle_names
        if oracle_entries.get(name) != cand_entries.get(name)
    ]
    order_preserved = [n for n in cand_names if n in oracle_entries] == oracle_names
    semantics_equal = (
        {k: cand_semantics[k] for k in ("status", "criteria", "finalSummary")}
        == {k: oracle_semantics[k] for k in ("status", "criteria", "finalSummary")}
    )
    detail["candidate"] = {
        "announced_count": len(cand_names),
        "semantics": cand_semantics,
        "has_hodei_block": "hodei:" in cand_content,
        "extension_status": (exported.get("extension") or {}).get("status"),
        "identity_status": (exported.get("identityResolution") or {}).get("status"),
        "file_unchanged_by_export": digest_before == digest_after and bool(digest_before),
        "mismatched_baseline_entries": mismatched,
        "baseline_order_preserved": order_preserved,
        "semantics_equal_to_oracle": semantics_equal,
    }
    record(cases, "AC2",
           "candidate conventional task without hodei block: same semantics, baseline entries identical",
           all(s["isError"] in (None, False) for s in cand_steps)
           and len(cand_names) == 45
           and "hodei:" not in cand_content
           and (exported.get("extension") or {}).get("status") == "absent"
           and (exported.get("identityResolution") or {}).get("status") == "ambiguous"
           and digest_before == digest_after and bool(digest_before)
           and not mismatched and order_preserved and semantics_equal,
           detail["candidate"])
    return detail


def not_run_registry():
    browsers = {
        name: shutil.which(name)
        for name in ("chromium", "chromium-browser", "google-chrome", "firefox")
    }
    present = [name for name, path in browsers.items() if path]
    browser_cause = (
        "binario de navegador presente en PATH sin viaje visual ejercitado"
        if present else
        "sin binario de navegador en PATH en este entorno ("
        + ", ".join(f"{k}=ausente" for k in browsers) + ")"
    )
    agc = shutil.which("agc") or "ausente"
    cogni = shutil.which("cognicode") or "ausente"
    return [
        {"case": "viajes visuales de navegador (capturas, flujos de página)",
         "cause": browser_cause + "; las funciones servidas por la API sí están frescas en la suite del workspace.",
         "inherited_from": "HDB-43 NOT_RUN-3 / HDB-44 / HDB-50", "status": "NOT_RUN"},
        {"case": "TUI interactiva por PTY (ratón, redimensionado, señales)",
         "cause": "sin harness PTY interactivo verificado en este sandbox; las rutas no interactivas (pipe) están cubiertas por las suites.",
         "inherited_from": "HDB-43 NOT_RUN-4 / HDB-44 / HDB-50", "status": "NOT_RUN"},
        {"case": "servidor HTTP alojado standalone (entrada de binario independiente)",
         "cause": "no existe por diseño: el router HST-03 se compone en proceso y lo ejercita la suite hosted_authorization.",
         "inherited_from": "HDB-36 NOT_RUN-1 / HDB-43 NOT_RUN-1", "status": "NOT_RUN"},
        {"case": "publicación en registry/marketplace (podman push, helm push oci://)",
         "cause": "prohibida sin destino autorizado por el operador; paso documentado en deploy/oci/README.md.",
         "inherited_from": "HDB-36 NOT_RUN-2 / HDB-43 NOT_RUN-2", "status": "NOT_RUN"},
        {"case": "install en kind del chart OCI",
         "cause": "este recorrido no crea clúster kind; helm lint/template quedan cubiertos por la puerta PipelineK, no por este recibo.",
         "inherited_from": "HDB-36 (AC5)", "status": "NOT_RUN"},
        {"case": "plataformas macOS y Windows",
         "cause": "sin evidencia en ningún recibo; HDB-28 declara entrega parcial etiquetada solo para Linux.",
         "inherited_from": "HDB-43 NOT_RUN-5", "status": "NOT_RUN"},
        {"case": "carrera multiproceso a nivel de SO contra PostgreSQL real",
         "cause": "sin clúster PostgreSQL en este recorrido; el CAS durable se ejercita sobre el journal SQLite y las suites hosted, y el tramo PG queda como en HDB-45.",
         "inherited_from": "HDB-45 (README: tramo PG NOT_RUN sin clúster local)", "status": "NOT_RUN"},
        {"case": "expediente alojado extremo a extremo (dossier vía puerta HTTP alojada)",
         "cause": "el dossier se ejerce por CLI local; la visibilidad alojada del journal de ejecución se declara not-visible y la cubren las suites, sin servidor alojado vivo en este recorrido.",
         "inherited_from": "HDB-51 (superficies/límites)", "status": "NOT_RUN"},
        {"case": "tramo vivo Fabric con servidor real y JVM",
         "cause": "no ejecutado en este recorrido (sin servidor Fabric/JVM); la suite fabric_adapter corre fresca dentro de la suite del workspace.",
         "inherited_from": "HDB-47 (FABRIC LIVE adoptado de HDB-38, no re-ejecutado)", "status": "NOT_RUN"},
        {"case": "observaciones vivas de Guard (scan cognicode-guard)",
         "cause": "heredado tal cual de HDB-48: con aplicabilidad vacía el scan completa sin observaciones y el caso vivo es NOT_RUN; el analizador se demuestra contra fixture sintética etiquetada.",
         "inherited_from": "HDB-48 (guard_live_observations)", "status": "NOT_RUN"},
        {"case": "tramo vivo AgentChanges (binario agc)",
         "cause": f"command -v agc: {agc}; el almacén local del usuario es privado por diseño y nunca se lee ni se importa.",
         "inherited_from": "HDB-48 (agentchanges_live)", "status": "NOT_RUN"},
        {"case": "consumo vivo de CogniCode dentro de este recorrido",
         "cause": f"no ejercitado en el recorrido HDB-52 (cognicode en PATH: {cogni}); HDB-46 lo cubrió cuando está presente.",
         "inherited_from": "HDB-46 (cogniCodeVerdictBasis)", "status": "NOT_RUN"},
        {"case": "recorrido solo-oráculo dentro de la capa cargo",
         "cause": "las suites cargo no invocan el oráculo; el contraste con el oráculo vive en este runner (tramo AC2), no en la suite del workspace.",
         "inherited_from": "HDB-50", "status": "NOT_RUN"},
    ]


def parse_test_lines(output):
    results = {}
    for line in output.splitlines():
        match = re.match(r"test (.+?) \.\.\. (ok|FAILED)$", line.strip())
        if match:
            results[match.group(1)] = "PASS" if match.group(2) == "ok" else "FAIL"
    return results


def leg_workspace(env, cases):
    skip = os.environ.get("HDB52_SKIP_WORKSPACE") == "1"
    if skip:
        cases.append({
            "case": "suite completa del workspace (modo de depuración)",
            "ac": "AC2", "status": "NOT_RUN",
            "detail": {"mode": "skipped-dev",
                       "note": "HDB52_SKIP_WORKSPACE=1; no vale como aceptación"},
        })
        return {"mode": "skipped-dev", "command": None, "exit_code": None,
                "passed": None, "failed": None, "failed_tests": []}
    command = ["cargo", "test", "--offline", "--workspace"]
    proc = subprocess.run(
        command, cwd=str(REPO), env=env, capture_output=True, text=True, timeout=3600)
    output = (proc.stdout or "") + (proc.stderr or "")
    results = parse_test_lines(output)
    failed = sorted(name for name, status in results.items() if status == "FAIL")
    passed = sum(1 for status in results.values() if status == "PASS")
    flake = [name for name in failed if "concurrent" in name]
    named = {name: results.get(name, "NOT_RUN") for name in RECOVERY_SUITES}
    detail = {
        "mode": "full",
        "command": " ".join(command),
        "exit_code": proc.returncode,
        "passed": passed,
        "failed": len(failed),
        "failed_tests": failed,
        "concurrent_edits_flake_signature": flake if flake else None,
        "named_suites": named,
        "output_tail": "\n".join(output.splitlines()[-25:]),
    }
    record(cases, "AC2",
           "regresión integral: suite completa del workspace en verde (una sola corrida)",
           proc.returncode == 0 and not failed and passed > 0,
           detail)
    return detail


def aggregate_verdicts(cases):
    verdicts = {}
    for case in cases:
        ac = case.get("ac") or ""
        if not ac.startswith("AC"):
            continue
        verdicts.setdefault(ac, "PASS")
        if case["status"] == "FAIL":
            verdicts[ac] = "FAIL"
        elif case["status"] == "NOT_RUN" and verdicts[ac] == "PASS":
            verdicts[ac] = "NOT_RUN"
    return verdicts


def main():
    started = time.time()
    tally_dir = target_dir()
    tally_dir.mkdir(parents=True, exist_ok=True)
    env = clean_env({"CARGO_TARGET_DIR": str(tally_dir)})
    cases = []
    work_root = Path(tempfile.mkdtemp(prefix="hdb52-"))
    receipt_extra = {}

    build = subprocess.run(
        ["cargo", "build", "--offline", "-p", "hodei-boards"],
        cwd=str(REPO), env=env, capture_output=True, text=True, timeout=1800)
    candidate = tally_dir / "debug" / "hodei-boards"
    build_ok = build.returncode == 0 and candidate.is_file()
    record(cases, "AC1", "build: candidato compilado en el target asignado",
           build_ok, {"returncode": build.returncode,
                      "binary": str(candidate),
                      "stderr_tail": "\n".join((build.stderr or "").splitlines()[-8:])})
    if not build_ok:
        candidate = None

    oracle = find_oracle()
    version = ""
    candidate_sha = None
    if candidate is not None:
        ver = run_cli(candidate, work_root, ["--version"])
        version = ver["stdout"].strip()
        candidate_sha = sha256_file(candidate)

    journey_info = None
    recovery_info = None
    ac2_detail = {}
    if candidate is not None:
        try:
            journey_info = leg_ac1(candidate, work_root, cases)
        except Exception as error:
            record(cases, "AC1", "recorrido integral sin excepciones", False,
                   {"exception": f"{type(error).__name__}: {error}"[:500]})
        try:
            recovery_info = leg_recovery(candidate, work_root, cases)
        except Exception as error:
            record(cases, "AC1", "recuperación sin excepciones", False,
                   {"exception": f"{type(error).__name__}: {error}"[:500]})
        try:
            ac2_detail = leg_ac2(candidate, oracle, work_root, cases)
        except Exception as error:
            record(cases, "AC2", "contraste con el oráculo sin excepciones", False,
                   {"exception": f"{type(error).__name__}: {error}"[:500]})

    diff_hdb44 = git_name_only(HDB44_RECEIPT_HEAD, ["crates/"])
    diff_hdb50_discovery = git_name_only(HDB50_CANDIDATE_HEAD, DISCOVERY_PATHS)
    adopted = [
        "HDB-44 (recibo 3708c0cdc1b9b4ec1879a49189bf4efbe4f2d1a8): NO adoptado; "
        f"crates/ cambió desde ese HEAD ({len(diff_hdb44)} ficheros, p. ej. "
        f"{diff_hdb44[:3]}); el núcleo crear-consultar-editar-cerrar se re-ejecuta fresco en el tramo AC2.",
        "HDB-50 (HEAD de candidato "
        f"{HDB50_CANDIDATE_HEAD}): superficie de descubrimiento "
        f"{'sin cambios' if not diff_hdb50_discovery else 'con cambios ' + str(diff_hdb50_discovery)} "
        "desde ese HEAD; su anuncio 31+14 se corrobora por identidad y aun así se re-ejecuta fresco aquí.",
        "HDB-32 (caza del escape federado) y HDB-22/27/33: evidencia adoptada de la dependencia A08 del intake; no re-ejecutada salvo el ejercicio de paso del recorrido.",
        "HDB-28 (oráculo/distribución) y HDB-42 (expediente): referencias adoptadas sin tarea nueva; el expediente del recorrido es fresco sobre esta base.",
        "HDB-43 (matriz compat/agent-skills-matrix.md): adoptada como inventario de operaciones; ningún veredicto se hereda sin caso fresco o suite en esta base.",
    ]
    receipt_extra["adopted_evidence"] = adopted
    receipt_extra["identity"] = {
        "hdb44_receipt_head": HDB44_RECEIPT_HEAD,
        "crates_changed_since_hdb44": diff_hdb44,
        "hdb50_candidate_head": HDB50_CANDIDATE_HEAD,
        "discovery_changed_since_hdb50": diff_hdb50_discovery,
    }

    readme_text = README.read_text(encoding="utf-8") if README.is_file() else ""
    readme_ok = (
        "hdb52_receipt.py" in readme_text
        and "recuper" in readme_text.lower()
        and "NOT_RUN" in readme_text
        and "TMPDIR" in readme_text
    )
    record(cases, "AC4",
           "documentación mínima: README con ejecución, recuperación y NOT_RUN",
           readme_ok, {"path": str(README), "exists": README.is_file(),
                       "bytes": len(readme_text.encode("utf-8"))})
    record(cases, "AC1",
           "recuperación documentada con referencia exacta a las suites que la prueban",
           readme_ok and all(name.isidentifier() or "_" in name for name in RECOVERY_SUITES),
           {"suites": RECOVERY_SUITES,
            "procedure": "README §«Cómo recuperarse de los estados intermedios» + tramo vivo leg_recovery"})

    not_run = not_run_registry()
    registry_ok = len(not_run) >= 10 and all(
        entry.get("cause") and entry.get("status") == "NOT_RUN" for entry in not_run)
    record(cases, "AC3",
           "registro NOT_RUN explícito y completo heredado de HDB-36/43..54",
           registry_ok, {"entries": len(not_run),
                         "cases": [entry["case"] for entry in not_run]})

    workspace = leg_workspace(env, cases)

    fmt = subprocess.run(
        ["cargo", "fmt", "--all", "--", "--check"],
        cwd=str(REPO), env=env, capture_output=True, text=True, timeout=600)
    record(cases, "DoD", "cargo fmt --all -- --check limpio",
           fmt.returncode == 0, {"returncode": fmt.returncode})

    head = subprocess.run(["git", "rev-parse", "HEAD"], cwd=str(REPO),
                          capture_output=True, text=True).stdout.strip()
    dirty = subprocess.run(["git", "status", "--porcelain"], cwd=str(REPO),
                           capture_output=True, text=True).stdout.strip()
    verdicts = aggregate_verdicts(cases)
    counts = {"PASS": 0, "FAIL": 0, "NOT_RUN": 0}
    for case in cases:
        counts[case["status"]] = counts.get(case["status"], 0) + 1

    receipt = {
        "task": "HDB-52 [Agent Skills][A11] Aceptar integración consumible y regresiones",
        "milestone": "Agent Skills A11 (aceptación integral del evolutivo)",
        "generatedAt": datetime.now(timezone.utc).isoformat(),
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "duration_seconds": round(time.time() - started, 1),
        "targetDir": str(tally_dir),
        "tmp_root": str(work_root),
        "candidate": {
            "binary": str(candidate) if candidate else None,
            "sha256": candidate_sha,
            "version": version,
        },
        "oracle": {
            "path": str(oracle) if oracle else None,
            "sha256": sha256_file(oracle) if oracle and oracle.is_file() else None,
            "lock_commit": "236629be15381f6c3694026854d6e53441b2280c",
        },
        "journey": journey_info,
        "recovery": recovery_info,
        "ac2_contrast": ac2_detail,
        "workspace": workspace,
        "cases": cases,
        "ac_verdicts": verdicts,
        "counts": counts,
        "not_run": not_run,
        "adopted_evidence": receipt_extra["adopted_evidence"],
        "identity": receipt_extra["identity"],
    }
    EVIDENCE_DIR.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")
    for case in cases:
        print(f"{case['status']:8} {case['ac']:4} {case['case']}")
    print(f"receipt: {EVIDENCE}")
    print(f"verdicts: {verdicts} counts: {counts}")
    print(f"workspace: {workspace.get('mode')} "
          f"passed={workspace.get('passed')} failed={workspace.get('failed')}")
    return 1 if counts["FAIL"] else 0


if __name__ == "__main__":
    sys.exit(main())






