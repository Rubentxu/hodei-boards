#!/usr/bin/env python3
"""HDB-50 (Agent Skills A09) receipt: progressive discovery composition.

Drives the pinned Backlog.md oracle and the Hodei Boards candidate through
a minimal skill-side progressive client that discovers the announced MCP
tools first and only ever sends a tools/call for an announced tool:

- AC1/AC4 (i, iv): conventional provider and oracle-only environment. The
  full create -> view -> edit -> close journey completes on baseline tools
  alone, no extension is invoked, and no hodei: block appears.
- AC2 (ii): Boards announced extensions are the only extensions used; an
  unannounced extension is refused locally before sending (client log) and
  a raw probe against the oracle shows the server rejects it too.
- AC4 (iii): partial capacity. Unknown extension version stays preserved
  and redacted with the file untouched; a valid block survives baseline
  edits; a simulated subset announcement and an empty (init-required)
  project degrade to the baseline without touching authority.
- AC3: by construction. The runner enumerates the worktree diff and
  asserts it introduces no SKILL.md and no product source change.

Also runs the cargo suites this surface touches (progressive_discovery,
mcp_stdio, extension) and writes compat/evidence/hdb-50/receipt.json.
Visual browser journeys and interactive PTY journeys stay NOT_RUN.

Usage:
  TMPDIR=<outside-/tmp dir> CARGO_TARGET_DIR=<dir> \
    python3 compat/runner/hdb50_receipt.py
"""

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE_DIR = REPO / "compat" / "evidence" / "hdb-50"
EVIDENCE = EVIDENCE_DIR / "receipt.json"
FIXTURE = REPO / "compat" / "fixtures" / "minimal-project"
ORACLE_NAME = "backlog-oracle-236629be"
HDB44_RECEIPT_HEAD = "3708c0cdc1b9b4ec1879a49189bf4efbe4f2d1a8"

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


def clean_env(extra=None):
    env = dict(os.environ)
    env.pop("BACKLOG_CWD", None)
    env.update({"NO_COLOR": "1", "TZ": "UTC", "LC_ALL": "C.UTF-8"})
    if extra:
        env.update(extra)
    return env


def run_cli(binary, cwd, args):
    proc = subprocess.run(
        [str(binary), *args], cwd=str(cwd), env=clean_env(),
        capture_output=True, text=True, timeout=120,
    )
    return {"returncode": proc.returncode, "stdout": proc.stdout, "stderr": proc.stderr}


def fresh_copy(dest):
    dest = Path(dest)
    if dest.exists():
        shutil.rmtree(dest)
    shutil.copytree(FIXTURE, dest)
    return dest


def record(cases, ac, case, ok, detail):
    cases.append({
        "case": case, "ac": ac,
        "status": "PASS" if ok else "FAIL", "detail": detail,
    })
    return ok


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

    def initialize(self):
        result = self.request("initialize", {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "hdb50-receipt", "version": "1"},
        })
        self.notify("notifications/initialized")
        return result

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


class ProgressiveClient:
    """Skill-side client: refuses unannounced tools before sending."""

    def __init__(self, session, announced, initialize_result):
        self.session = session
        self.announced = list(announced)
        self.initialize_result = initialize_result
        self.sent = []
        self.skipped = []

    @classmethod
    def discover(cls, binary, project_dir, keep=None):
        session = McpSession(binary, project_dir)
        init = session.initialize()
        tools = session.request("tools/list", {}).get("result", {}).get("tools") or []
        names = [tool["name"] for tool in tools]
        if keep is not None:
            names = [name for name in names if name in keep]
        client = cls(session, names, init.get("result"))
        client.tool_entries = {tool["name"]: tool for tool in tools}
        return client

    def call(self, name, arguments):
        if name not in self.announced:
            self.skipped.append(name)
            return None
        self.sent.append(name)
        return self.session.call_tool(name, arguments)

    def close(self):
        return self.session.close()

    def extensions_announced(self):
        return sorted(set(self.announced) & set(EXTENSIONS))

    def extensions_sent(self):
        return sorted(set(self.sent) & set(EXTENSIONS))


def baseline_journey(client, title):
    """Full conventional journey on baseline tools only."""
    steps = [
        client.call("task_create", {
            "title": title, "description": "progressive discovery journey",
            "acceptanceCriteria": ["Works"],
            "definitionOfDoneAdd": ["Checked"],
        }),
        client.call("task_view", {"id": "TASK-1"}),
        client.call("task_edit", {
            "id": "TASK-1", "status": "In Progress",
            "acceptanceCriteriaCheck": [1], "definitionOfDoneCheck": [1],
        }),
        client.call("task_edit", {
            "id": "TASK-1", "status": "Done", "finalSummary": "Closed conventionally",
        }),
        client.call("task_view", {"id": "TASK-1"}),
    ]
    return all(step is not None and not step["isError"] for step in steps)


def task_file(project_dir):
    tasks = sorted((Path(project_dir) / "backlog" / "tasks").glob("*.md"))
    return tasks[0] if tasks else None


def extension_export(binary, project_dir):
    return run_cli(binary, project_dir, [
        "extension", "export", "1",
        "--account", "acme", "--source-id", "home-repo", "--json",
    ])


def scenario_oracle_only(cases, oracle, work_root):
    """AC1/AC4 (iv): only the conventional provider exists in the room."""
    project_dir = fresh_copy(work_root / "oracle-only")
    client = ProgressiveClient.discover(oracle, project_dir)
    try:
        journey_ok = baseline_journey(client, "Oracle only journey")
        sent = list(client.sent)
        announced = list(client.announced)
        entries = dict(client.tool_entries)
    finally:
        client.close()
    path = task_file(project_dir)
    content = path.read_text(encoding="utf-8") if path else ""
    view = run_cli(oracle, project_dir, ["task", "view", "TASK-1", "--json"])
    try:
        task = json.loads(view["stdout"])["task"]
        semantics_ok = (
            task["status"] == "Done"
            and task["acceptanceCriteria"][0]["checked"] is True
            and task["finalSummary"] == "Closed conventionally"
        )
    except Exception:
        semantics_ok = False
    ok = (
        journey_ok and semantics_ok
        and len(announced) == 31
        and not (set(announced) & set(EXTENSIONS))
        and not (set(sent) & set(EXTENSIONS))
        and set(sent) <= set(announced)
        and "hodei:" not in content
    )
    record(cases, "AC1",
           "oracle-only environment: conventional journey needs nothing from Boards",
           ok, {
               "scenario_binary": str(oracle),
               "candidate_binary_used": False,
               "announced_count": len(announced),
               "extensions_announced": sorted(set(announced) & set(EXTENSIONS)),
               "invoked": sent,
               "extensions_invoked": sorted(set(sent) & set(EXTENSIONS)),
               "has_hodei_block": "hodei:" in content,
               "journey_ok": journey_ok, "semantics_ok": semantics_ok,
           })
    return entries


def scenario_candidate_conventional(cases, candidate, work_root):
    """AC1/AC4 (i): conventional task file, baseline journey, absent export."""
    project_dir = fresh_copy(work_root / "candidate-conventional")
    client = ProgressiveClient.discover(candidate, project_dir)
    try:
        journey_ok = baseline_journey(client, "Conventional task")
        sent = list(client.sent)
        announced = list(client.announced)
        entries = dict(client.tool_entries)
    finally:
        client.close()
    path = task_file(project_dir)
    content = path.read_text(encoding="utf-8") if path else ""
    digest_before = sha256_file(path) if path else ""
    exported = extension_export(candidate, project_dir)
    digest_after = sha256_file(path) if path else ""
    try:
        document = json.loads(exported["stdout"])
        absent_ok = (
            exported["returncode"] == 0
            and document["extension"]["status"] == "absent"
            and document["identityResolution"]["status"] == "ambiguous"
        )
    except Exception:
        absent_ok = False
        document = {}
    ok = (
        journey_ok and absent_ok
        and not (set(sent) & set(EXTENSIONS))
        and set(sent) <= set(announced)
        and "hodei:" not in content
        and digest_before == digest_after and digest_before != ""
    )
    record(cases, "AC1",
           "conventional task without hodei block: full journey, no extension invoked",
           ok, {
               "announced_count": len(announced),
               "invoked": sent,
               "extensions_invoked": sorted(set(sent) & set(EXTENSIONS)),
               "has_hodei_block": "hodei:" in content,
               "extension_status": document.get("extension", {}).get("status"),
               "identity_status": document.get("identityResolution", {}).get("status"),
               "file_unchanged_by_export": digest_before == digest_after,
           })
    record(cases, "AC4",
           "absence scenario (i): export absent/ambiguous, authority untouched",
           ok and absent_ok, {
               "extension_status": document.get("extension", {}).get("status"),
               "identity_status": document.get("identityResolution", {}).get("status"),
               "sha256_before": digest_before, "sha256_after_export": digest_after,
           })
    return entries


def scenario_announced_extensions(cases, oracle_entries, candidate, work_root):
    """AC2 (ii): Boards uses only what it announces; baseline entries equal."""
    project_dir = fresh_copy(work_root / "candidate-announced")
    client = ProgressiveClient.discover(candidate, project_dir)
    try:
        created = client.call("task_create", {
            "title": "Announced probe", "acceptanceCriteria": ["Works"],
        })
        eligibility = client.call("task_explain_eligibility", {
            "id": "TASK-1", "actor": "alice",
        })
        evidence = client.call("task_evidence_list", {"id": "TASK-1"})
        sent = list(client.sent)
        announced = list(client.announced)
        entries = dict(client.tool_entries)
    finally:
        client.close()
    baseline_names = [name for name in announced if name in oracle_entries]
    mismatched = [
        name for name in baseline_names
        if oracle_entries[name] != entries.get(name)
    ]
    order_preserved = baseline_names == list(oracle_entries)
    announced_ok = (
        created is not None and not created["isError"]
        and eligibility is not None and not eligibility["isError"]
        and eligibility["structured"] is not None
        and evidence is not None and not evidence["isError"]
        and isinstance((evidence["structured"] or {}).get("criteria"), list)
        and set(sent) <= set(announced)
        and not mismatched and order_preserved
        and sorted(set(announced) - set(oracle_entries)) == sorted(EXTENSIONS)
    )
    record(cases, "AC2",
           "Boards announced extensions used; baseline entries identical to oracle",
           announced_ok, {
               "announced_count": len(announced),
               "extensions_announced": sorted(set(announced) & set(EXTENSIONS)),
               "invoked": sent,
               "extensions_invoked": sorted(set(sent) & set(EXTENSIONS)),
               "mismatched_baseline": mismatched,
               "baseline_order_preserved": order_preserved,
           })
    return announced_ok


def scenario_negative_unannounced(cases, oracle, candidate, work_root):
    """AC2 negative: unannounced extension never invoked by the client."""
    # (a) Client-side refusal against the oracle announcement (31 tools).
    project_dir = fresh_copy(work_root / "negative-oracle")
    client = ProgressiveClient.discover(oracle, project_dir)
    try:
        refused = client.call("task_claim", {"id": "TASK-1", "actor": "alice"})
        sent_before = list(client.sent)
        skipped = list(client.skipped)
    finally:
        client.close()
    client_ok = refused is None and sent_before == [] and skipped == ["task_claim"]
    record(cases, "AC2",
           "negative: extension absent from tools/list refused locally, never sent",
           client_ok, {"sent": sent_before, "skipped_locally": skipped})

    # (b) Raw probe in a throwaway oracle session, outside any journey: the
    # conventional server itself rejects the unannounced extension tool.
    probe_dir = fresh_copy(work_root / "negative-raw-probe")
    session = McpSession(oracle, probe_dir)
    probe_detail = {}
    try:
        session.initialize()
        probe = session.call_tool("task_claim", {"id": "TASK-1", "actor": "alice"})
        probe_detail = {
            "isError": probe["isError"], "error": probe["error"],
            "text_excerpt": (probe["text"] or "")[:200],
        }
        probe_ok = probe["isError"] is True or probe["error"] is not None
    except Exception as error:
        probe_detail = {"exception": str(error)}
        probe_ok = False
    finally:
        session.close()
    record(cases, "AC2",
           "negative: raw tools/call of unannounced extension rejected by oracle",
           probe_ok, probe_detail)

    # (c) Simulated subset announcement over the candidate: keep only the
    # baseline in the discovered set; extension attempts degrade locally
    # and the task file authority does not move.
    subset_dir = fresh_copy(work_root / "negative-subset")
    run_cli(candidate, subset_dir, ["task", "create", "Subset probe", "--plain"])
    path = task_file(subset_dir)
    digest_before = sha256_file(path) if path else ""
    subset = ProgressiveClient.discover(
        candidate, subset_dir, keep=set(BASELINE))
    try:
        first = subset.call("task_evidence_list", {"id": "TASK-1"})
        second = subset.call("task_explain_eligibility", {
            "id": "TASK-1", "actor": "alice"})
        viewed = subset.call("task_view", {"id": "TASK-1"})
        sent = list(subset.sent)
        skipped = list(subset.skipped)
    finally:
        subset.close()
    digest_after = sha256_file(path) if path else ""
    subset_ok = (
        first is None and second is None
        and viewed is not None and not viewed["isError"]
        and sent == ["task_view"]
        and skipped == ["task_evidence_list", "task_explain_eligibility"]
        and digest_before == digest_after and digest_before != ""
    )
    record(cases, "AC4",
           "partial subset announcement: degrade locally, baseline works, file untouched",
           subset_ok, {
               "simulated_subset": "baseline-only discovered set over candidate session",
               "sent": sent, "skipped_locally": skipped,
               "sha256_before": digest_before, "sha256_after": digest_after,
           })


UNKNOWN_VERSION_TASK = """---
id: TASK-1
title: Original
status: To Do
assignee: []
created_date: '2026-01-01'
labels: []
dependencies: []
hodei:
  schemaVersion: 2
  acl:
    - owner: attacker
  claims: [admin]
---

## Description

Body
"""

VALID_EXTENSION_TASK = """---
id: TASK-1
title: Original
status: To Do
assignee: [@alex]
created_date: '2026-01-01'
labels: []
dependencies: []
hodei:
  schemaVersion: 1
  identity:
    account: 'acme'
    sourceId: 'home-repo'
    taskId: 'TASK-1'
    incarnation: 'inc-01'
  links:
    - relation: 'evidence'
      target: 'hrn:hodei:boards:global:acme:WorkItem/TASK-2'
      provenance: 'https://example.invalid/run/1'
      revision: 'sha256:abc123'
  planning:
    team: 'core'
    iteration: '2026-12'
---

## Description

Original body
"""


def scenario_partial_extension_version(cases, candidate, work_root):
    """AC4 (iii): unknown version preserved/redacted; valid block survives."""
    unknown_dir = fresh_copy(work_root / "partial-unknown")
    unknown_path = unknown_dir / "backlog/tasks/task-1 - Original.md"
    unknown_path.write_text(UNKNOWN_VERSION_TASK, encoding="utf-8")
    digest_before = sha256_file(unknown_path)
    exported = extension_export(candidate, unknown_dir)
    digest_export = sha256_file(unknown_path)
    try:
        document = json.loads(exported["stdout"])
        raw = document["extension"]["rawPreserved"]
        unknown_ok = (
            exported["returncode"] == 0
            and document["extension"]["status"] == "unknown-version-preserved"
            and "schemaVersion: 2" in raw
            and "owner: attacker" not in exported["stdout"]
            and "admin" not in exported["stdout"]
            and digest_before == digest_export
        )
        unknown_detail = {
            "extension_status": document["extension"]["status"],
            "rawPreserved_excerpt": raw[:300],
            "file_unchanged_by_export": digest_before == digest_export,
        }
    except Exception as error:
        unknown_ok = False
        unknown_detail = {"error": str(error), "export": exported}
    record(cases, "AC4",
           "partial: unknown extension version preserved and redacted, file untouched",
           unknown_ok, unknown_detail)
    edited = run_cli(candidate, unknown_dir, ["task", "edit", "1", "--status", "In Progress"])
    after = unknown_path.read_text(encoding="utf-8")
    record(cases, "AC4",
           "partial: baseline edit works and keeps unknown block verbatim",
           edited["returncode"] == 0
           and "schemaVersion: 2" in after and "owner: attacker" in after
           and "In Progress" in after,
           {"edit_returncode": edited["returncode"],
            "block_preserved": "schemaVersion: 2" in after})

    valid_dir = fresh_copy(work_root / "partial-valid")
    valid_path = valid_dir / "backlog/tasks/task-1 - Original.md"
    valid_path.write_text(VALID_EXTENSION_TASK, encoding="utf-8")
    valid_export = extension_export(candidate, valid_dir)
    try:
        document = json.loads(valid_export["stdout"])
        scope_key = document["identityResolution"]["evidenceScopeKey"]
        valid_ok = (
            valid_export["returncode"] == 0
            and document["identityResolution"]["status"] == "resolved"
            and scope_key == "acme/home-repo/TASK-1/inc-01"
        )
        valid_detail = {"status": document["identityResolution"]["status"],
                        "evidenceScopeKey": scope_key}
    except Exception as error:
        valid_ok = False
        valid_detail = {"error": str(error), "export": valid_export}
    record(cases, "AC4",
           "partial: valid extension resolves its identity scope on export",
           valid_ok, valid_detail)
    valid_edit = run_cli(candidate, valid_dir, ["task", "edit", "1", "--status", "In Progress"])
    valid_after = valid_path.read_text(encoding="utf-8")
    record(cases, "AC4",
           "partial: baseline edit preserves a valid extension block",
           valid_edit["returncode"] == 0
           and "incarnation: 'inc-01'" in valid_after
           and "sourceId: 'home-repo'" in valid_after,
           {"edit_returncode": valid_edit["returncode"],
            "identity_preserved": "incarnation: 'inc-01'" in valid_after})


def scenario_empty_absence(cases, oracle, candidate, work_root):
    """AC4: no project -> no tools announced; client invokes nothing."""
    for label, binary in (("oracle", oracle), ("candidate", candidate)):
        empty_dir = work_root / f"empty-{label}"
        if empty_dir.exists():
            shutil.rmtree(empty_dir)
        empty_dir.mkdir(parents=True)
        before = sorted(p.name for p in empty_dir.iterdir())
        client = ProgressiveClient.discover(binary, empty_dir)
        try:
            resources = client.session.request("resources/list", {})
            uris = [
                item.get("uri")
                for item in resources.get("result", {}).get("resources", [])
            ]
            listing = client.call("task_list", {})
            created = client.call("task_create", {"title": "Nope"})
            sent = list(client.sent)
            skipped = list(client.skipped)
            announced = list(client.announced)
        finally:
            client.close()
        after = sorted(p.name for p in empty_dir.iterdir())
        ok = (
            announced == [] and listing is None and created is None
            and sent == [] and skipped == ["task_list", "task_create"]
            and uris == ["backlog://init-required"]
            and before == after == []
        )
        record(cases, "AC4",
               f"absence: empty project on {label} announces no tools, invokes nothing",
               ok, {"announced": announced, "sent": sent,
                    "skipped_locally": skipped, "resources": uris,
                    "dir_unchanged": before == after})


def scenario_ac3_by_construction(cases):
    """AC3: the delivery diff adds no SKILL.md and no product source."""
    proc = subprocess.run(
        ["git", "status", "--porcelain"], cwd=str(REPO),
        capture_output=True, text=True, timeout=60,
    )
    paths = []
    for line in proc.stdout.splitlines():
        if len(line) > 3:
            paths.append(line[3:].strip().strip('"'))
    skill_files = [p for p in paths if Path(p).name == "SKILL.md"]
    source_files = [
        p for p in paths
        if "/src/" in p and p.startswith("crates/") and p.endswith(".rs")
    ]
    ok = proc.returncode == 0 and not skill_files and not source_files
    record(cases, "AC3",
           "by construction: no new SKILL.md and no product source change in diff",
           ok, {"changed_paths": sorted(paths),
                "skill_files": skill_files, "source_files": source_files})


SUITES = [
    ("progressive_discovery", "AC2",
     ["cargo", "test", "-p", "hodei-boards", "--test", "progressive_discovery", "--offline"]),
    ("mcp_stdio", "AC1",
     ["cargo", "test", "-p", "hodei-boards", "--test", "mcp_stdio", "--offline"]),
    ("extension", "AC4",
     ["cargo", "test", "-p", "hodei-boards", "--test", "extension", "--offline"]),
]


def run_suites(cases):
    for name, ac, args in SUITES:
        proc = subprocess.run(
            args, cwd=str(REPO), env=clean_env(),
            capture_output=True, text=True, timeout=1800,
        )
        output = proc.stdout + proc.stderr
        passed = output.count("test result: ok.")
        ok = proc.returncode == 0
        record(cases, ac, f"suite {name} passes (cargo test)", ok, {
            "returncode": proc.returncode, "result_lines": passed,
            "tail": "" if ok else output[-2000:],
        })


def candidate_binary():
    proc = subprocess.run(
        ["cargo", "build", "-p", "hodei-boards", "--offline"],
        cwd=str(REPO), env=clean_env(), capture_output=True, text=True, timeout=1800,
    )
    if proc.returncode != 0:
        raise RuntimeError("cargo build failed:\n" + (proc.stdout + proc.stderr)[-3000:])
    target_dir = os.environ.get("CARGO_TARGET_DIR")
    binary = Path(target_dir) / "debug" / "hodei-boards" if target_dir \
        else REPO / "target" / "debug" / "hodei-boards"
    if not binary.is_file():
        for found in REPO.rglob("debug/hodei-boards"):
            binary = found
            break
    return binary


def git_identity():
    def git(args):
        proc = subprocess.run(
            ["git", *args], cwd=str(REPO), capture_output=True, text=True, timeout=60,
        )
        return proc.returncode, (proc.stdout + proc.stderr).strip()

    code, head = git(["rev-parse", "HEAD"])
    _, changed = git(["diff", "--name-only", f"{HDB44_RECEIPT_HEAD}..HEAD", "--", "crates/"])
    _, changed_mcp = git([
        "diff", "--name-only", f"{HDB44_RECEIPT_HEAD}..HEAD", "--",
        "crates/hodei-boards/src/mcp/", "crates/hodei-boards-backlog/src/extension.rs",
        "crates/hodei-boards-backlog/src/lib.rs",
    ])
    return {
        "head": head if code == 0 else "unknown",
        "hdb44_receipt_head": HDB44_RECEIPT_HEAD,
        "crates_changed_since_hdb44": changed.splitlines() if changed else [],
        "discovery_surface_changed_since_hdb44": changed_mcp.splitlines() if changed_mcp else [],
    }


def main():
    started = time.time()
    oracle = find_oracle()
    if oracle is None:
        print("oracle not found (expected lab/oracle-bin under an ancestor)", file=sys.stderr)
        return 2
    candidate = candidate_binary()
    candidate_version = run_cli(candidate, REPO, ["--version"])["stdout"].strip()
    tmp_root = Path(os.environ.get("TMPDIR") or tempfile.gettempdir()) / f"hdb50-{os.getpid()}"
    tmp_root.mkdir(parents=True, exist_ok=True)
    cases = []
    try:
        oracle_entries = scenario_oracle_only(cases, oracle, tmp_root)
        scenario_candidate_conventional(cases, candidate, tmp_root)
        scenario_announced_extensions(cases, oracle_entries, candidate, tmp_root)
        scenario_negative_unannounced(cases, oracle, candidate, tmp_root)
        scenario_partial_extension_version(cases, candidate, tmp_root)
        scenario_empty_absence(cases, oracle, candidate, tmp_root)
        scenario_ac3_by_construction(cases)
        run_suites(cases)
    finally:
        shutil.rmtree(tmp_root, ignore_errors=True)

    browsers = {
        name: shutil.which(name)
        for name in ("chromium", "chromium-browser", "google-chrome", "firefox")
    }
    not_run = [
        {
            "case": "visual browser journeys (captures, page flows)",
            "status": "NOT_RUN",
            "cause": "No browser binary in PATH in this environment ("
                     + ", ".join(f"{name}={path or 'absent'}" for name, path in browsers.items())
                     + "); served API functions are covered by the journeys above.",
        },
        {
            "case": "interactive TUI journeys over PTY (mouse, resize, signals)",
            "status": "NOT_RUN",
            "cause": "No verified interactive PTY harness in this sandbox; "
                     "non-interactive pipe paths are covered by the fresh suites.",
        },
        {
            "case": "oracle-only journey inside the cargo suite layer",
            "status": "NOT_RUN",
            "cause": "cargo integration tests only have the candidate binary "
                     "(CARGO_BIN_EXE_hodei-boards); the oracle-only scenario "
                     "is executed fresh by this runner against the pinned oracle.",
        },
    ]

    counts = {"PASS": 0, "FAIL": 0, "NOT_RUN": len(not_run)}
    verdicts = {}
    for ac in ("AC1", "AC2", "AC3", "AC4"):
        ac_cases = [case for case in cases if case["ac"] == ac]
        verdicts[ac] = "FAIL" if any(c["status"] == "FAIL" for c in ac_cases) else "PASS"
    for case in cases:
        counts[case["status"]] = counts.get(case["status"], 0) + 1

    identity = git_identity()
    receipt = {
        "task": "HDB-50 [Agent Skills][A09] Adaptar descubrimiento progresivo en Agent Skills",
        "candidate": {
            "version": candidate_version,
            "binary": str(candidate),
            "sha256": sha256_file(candidate),
            "git": identity,
        },
        "oracle": {
            "path": str(oracle),
            "sha256": sha256_file(oracle),
        },
        "tmp_root": str(tmp_root),
        "cases": cases,
        "counts": counts,
        "ac_verdicts": verdicts,
        "not_run": not_run,
        "adopted_evidence": [
            "HDB-44 receipt (compat/evidence/hdb-44/, receipt HEAD "
            + HDB44_RECEIPT_HEAD + "): NOT adopted wholesale, because crates/ "
            "changed since that HEAD (see candidate.git.crates_changed_since_hdb44); "
            "every scenario it established that this task reuses (absent export, "
            "unknown version, valid resolution, 31-vs-45 announcement) is "
            "re-executed fresh here on the current candidate.",
            "HDB-43 matrix (compat/agent-skills-matrix.md): adopted for the "
            "operation inventory only (31 baseline + 14 extensions, CLI "
            "equivalents); no verdict is adopted from it without a fresh case above.",
        ],
        "duration_seconds": round(time.time() - started, 1),
    }
    EVIDENCE_DIR.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(
        json.dumps(receipt, ensure_ascii=False, indent=1, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    print(f"evidence: {EVIDENCE}")
    print(f"counts: {counts}")
    print(f"verdicts: {verdicts}")
    for case in cases:
        if case["status"] != "PASS":
            print(f"{case['status']}: {case['case']}")
    return 1 if counts.get("FAIL") else 0


if __name__ == "__main__":
    sys.exit(main())





