#!/usr/bin/env python3
"""HDB-44 (Agent Skills A02) receipt: skill interoperability without authority change.

Drives the pinned Backlog.md oracle and the Hodei Boards candidate through
real backlog-agile-workflow journeys in isolated fixture copies (under
$TMPDIR, outside /tmp when TMPDIR points there):

- AC1: create -> view -> edit (check criteria) -> close with criteria, over
  both the CLI and MCP, comparing normalized stdout/stderr/exit codes, the
  JSON view semantics and the resulting file trees.
- AC2: discovery (MCP initialize/tools/resources/prompts, CLI instructions
  and --version identity) identifies each provider and its announced
  capabilities; the candidate baseline matches the oracle tool contract.
- AC3: a conventional task without the hodei extension block keeps the
  same authority and journey; export reports absence read-only, an unknown
  extension version stays preserved and uninterpreted, and baseline edits
  never rewrite the extension block.

Also runs the cargo suites this surface touches and writes
compat/evidence/hdb-44/receipt.json with per-AC verdicts. Visual browser
journeys and interactive PTY TUI journeys are recorded as NOT_RUN, never
as PASS. Prior parity evidence (HDB-17/HDB-28/HDB-43) is adopted by
identity where the matrix already established it; everything journey-level
is executed fresh here.

Usage:
  TMPDIR=<outside-/tmp dir> CARGO_TARGET_DIR=<dir> \
    python3 compat/runner/hdb44_receipt.py
"""

import difflib
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE_DIR = REPO / "compat" / "evidence" / "hdb-44"
EVIDENCE = EVIDENCE_DIR / "receipt.json"
FIXTURE = REPO / "compat" / "fixtures" / "minimal-project"
ORACLE_NAME = "backlog-oracle-236629be"

UUID_RE = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", re.I)
ISO_RE = re.compile(r"20\d\d-\d\d-\d\dT\d\d:\d\d:\d\dZ")
TS_RE = re.compile(r"20\d\d-\d\d-\d\d \d\d:\d\d")
DATE_RE = re.compile(r"20\d\d-\d\d-\d\d")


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


def normalize_string(text, bases):
    for value in bases:
        if value:
            text = text.replace(value, "<BASE>")
    text = UUID_RE.sub("<UUID>", text)
    text = ISO_RE.sub("<TS>", text)
    text = TS_RE.sub("<TS>", text)
    return text


def bases_of(base):
    values = []
    for value in (str(base), os.path.realpath(str(base))):
        if value and value not in values:
            values.append(value)
    return sorted(values, key=len, reverse=True)


def normalize(value, base):
    bases = bases_of(base) if isinstance(base, (str, Path)) else list(base)
    if isinstance(value, dict):
        return {key: normalize(item, bases) for key, item in sorted(value.items())}
    if isinstance(value, list):
        return [normalize(item, bases) for item in value]
    if isinstance(value, str):
        return normalize_string(value, bases)
    return value


def diff_excerpt(left, right, limit=3000):
    left_text = json.dumps(left, ensure_ascii=False, indent=1, sort_keys=True)
    right_text = json.dumps(right, ensure_ascii=False, indent=1, sort_keys=True)
    lines = list(difflib.unified_diff(
        left_text.splitlines(), right_text.splitlines(),
        "oracle", "candidate", lineterm="",
    ))
    text = "\n".join(lines)
    return text[:limit] + ("\n... (truncated)" if len(text) > limit else "")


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


def snapshot_tree(root, base):
    entries = {}
    root = Path(root)
    for directory, dirs, files in os.walk(root):
        dirs.sort()
        files.sort()
        for name in files:
            path = Path(directory) / name
            rel = str(path.relative_to(root))
            raw = path.read_bytes()
            try:
                entries[rel] = normalize_string(raw.decode("utf-8"), bases_of(base))
            except UnicodeDecodeError:
                entries[rel] = "<binary:" + hashlib.sha256(raw).hexdigest()[:16] + ">"
    return entries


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
            "clientInfo": {"name": "hdb44-receipt", "version": "1"},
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


def compare_step(cases, ac, label, oracle_result, candidate_result, oracle_base, candidate_base):
    left = normalize(oracle_result, oracle_base)
    right = normalize(candidate_result, candidate_base)
    ok = left == right
    cases.append({
        "case": label,
        "ac": ac,
        "status": "PASS" if ok else "FAIL",
        "detail": {"match": True} if ok else {"diff": diff_excerpt(left, right)},
    })
    return ok


def ac1_cli_journey(cases, oracle, candidate, work_root):
    oracle_dir = fresh_copy(work_root / "ac1-cli-oracle")
    candidate_dir = fresh_copy(work_root / "ac1-cli-candidate")
    steps = [
        ("AC1 CLI create with criteria matches the oracle",
         ["task", "create", "Fix login", "--description", "Users cannot sign in",
          "--ac", "Sign-in works", "--ac", "Error shown", "--dod", "Tests pass", "--plain"]),
        ("AC1 CLI view (plain) after create matches the oracle",
         ["task", "view", "TASK-1", "--plain"]),
        ("AC1 CLI edit checks criteria and starts work matches the oracle",
         ["task", "edit", "TASK-1", "--status", "In Progress",
          "--check-ac", "1", "--check-ac", "2", "--check-dod", "1", "--plain"]),
        ("AC1 CLI close with criteria and final summary matches the oracle",
         ["task", "edit", "TASK-1", "--status", "Done",
          "--final-summary", "Fixed sign-in", "--plain"]),
        ("AC1 CLI list after close matches the oracle",
         ["task", "list", "--plain"]),
    ]
    for label, args in steps:
        compare_step(
            cases, "AC1", label,
            run_cli(oracle, oracle_dir, args),
            run_cli(candidate, candidate_dir, args),
            oracle_dir, candidate_dir,
        )
    # JSON semantics after create would need a fresh copy; here the final
    # JSON view proves the closed state identically on both providers.
    for label, args in [
        ("AC1 CLI final JSON view semantics match the oracle",
         ["task", "view", "TASK-1", "--json"]),
    ]:
        oracle_json = run_cli(oracle, oracle_dir, args)
        candidate_json = run_cli(candidate, candidate_dir, args)
        try:
            left = normalize(json.loads(oracle_json["stdout"]), oracle_dir)
            right = normalize(json.loads(candidate_json["stdout"]), candidate_dir)
            parsed_ok = left == right
            detail = {"match": True} if parsed_ok else {"diff": diff_excerpt(left, right)}
        except Exception as error:
            parsed_ok = False
            detail = {"error": str(error), "oracle": oracle_json, "candidate": candidate_json}
        cases.append({
            "case": label, "ac": "AC1",
            "status": "PASS" if parsed_ok else "FAIL",
            "detail": detail,
        })
    # Explicit semantic assertions on the candidate final state.
    final = json.loads(run_cli(candidate, candidate_dir, ["task", "view", "TASK-1", "--json"])["stdout"])
    task = final["task"]
    semantic_ok = (
        task["status"] == "Done"
        and task["acceptanceCriteriaCompleted"] == 2
        and task["acceptanceCriteriaCount"] == 2
        and all(item["checked"] for item in task["acceptanceCriteria"])
        and all(item["checked"] for item in task["definitionOfDone"])
        and task["finalSummary"] == "Fixed sign-in"
    )
    cases.append({
        "case": "AC1 CLI candidate closed state keeps checked criteria semantics",
        "ac": "AC1",
        "status": "PASS" if semantic_ok else "FAIL",
        "detail": {
            "status": task["status"],
            "acceptanceCriteriaCompleted": task["acceptanceCriteriaCompleted"],
            "acceptanceCriteriaCount": task["acceptanceCriteriaCount"],
            "finalSummary": task["finalSummary"],
        } if semantic_ok else {"task": normalize(task, candidate_dir)},
    })
    oracle_tree = snapshot_tree(oracle_dir, oracle_dir)
    candidate_tree = snapshot_tree(candidate_dir, candidate_dir)
    tree_ok = oracle_tree == candidate_tree
    cases.append({
        "case": "AC1 CLI resulting file trees match the oracle (format preserved)",
        "ac": "AC1",
        "status": "PASS" if tree_ok else "FAIL",
        "detail": {"match": True, "files": sorted(candidate_tree)} if tree_ok
        else {"diff": diff_excerpt(oracle_tree, candidate_tree)},
    })


def run_mcp_journey(binary, project_dir, calls):
    session = McpSession(binary, project_dir)
    try:
        session.initialize()
        results = {}
        for label, tool, arguments in calls:
            results[label] = session.call_tool(tool, arguments)
        return results
    finally:
        session.close()


def ac1_mcp_journey(cases, oracle, candidate, work_root):
    oracle_dir = fresh_copy(work_root / "ac1-mcp-oracle")
    candidate_dir = fresh_copy(work_root / "ac1-mcp-candidate")
    calls = [
        ("create", "task_create", {
            "title": "MCP close journey", "description": "via mcp",
            "acceptanceCriteria": ["Works via MCP"],
            "definitionOfDoneAdd": ["Checked via MCP"],
        }),
        ("view", "task_view", {"id": "TASK-1"}),
        ("edit-progress", "task_edit", {
            "id": "TASK-1", "status": "In Progress",
            "acceptanceCriteriaCheck": [1], "definitionOfDoneCheck": [1],
        }),
        ("edit-done", "task_edit", {
            "id": "TASK-1", "status": "Done", "finalSummary": "Finished via MCP",
        }),
        ("view-final", "task_view", {"id": "TASK-1"}),
    ]
    oracle_results = run_mcp_journey(oracle, oracle_dir, calls)
    candidate_results = run_mcp_journey(candidate, candidate_dir, calls)
    labels = {
        "create": "AC1 MCP create with criteria matches the oracle",
        "view": "AC1 MCP view after create matches the oracle",
        "edit-progress": "AC1 MCP edit checks criteria and starts work matches the oracle",
        "edit-done": "AC1 MCP close with criteria matches the oracle",
        "view-final": "AC1 MCP final view matches the oracle",
    }
    for key, tool, _arguments in calls:
        left = normalize(oracle_results[key], oracle_dir)
        right = normalize(candidate_results[key], candidate_dir)
        ok = left == right
        cases.append({
            "case": labels[key], "ac": "AC1",
            "status": "PASS" if ok else "FAIL",
            "detail": {"match": True, "tool": tool} if ok
            else {"diff": diff_excerpt(left, right)},
        })
    oracle_tree = snapshot_tree(oracle_dir, oracle_dir)
    candidate_tree = snapshot_tree(candidate_dir, candidate_dir)
    tree_ok = oracle_tree == candidate_tree
    cases.append({
        "case": "AC1 MCP resulting file trees match the oracle (format preserved)",
        "ac": "AC1",
        "status": "PASS" if tree_ok else "FAIL",
        "detail": {"match": True, "files": sorted(candidate_tree)} if tree_ok
        else {"diff": diff_excerpt(oracle_tree, candidate_tree)},
    })
    # Cross-surface check: the CLI JSON view reads the MCP-closed task.
    oracle_final = run_cli(oracle, oracle_dir, ["task", "view", "TASK-1", "--json"])
    candidate_final = run_cli(candidate, candidate_dir, ["task", "view", "TASK-1", "--json"])
    try:
        left = normalize(json.loads(oracle_final["stdout"]), oracle_dir)
        right = normalize(json.loads(candidate_final["stdout"]), candidate_dir)
        ok = left == right
        detail = {"match": True} if ok else {"diff": diff_excerpt(left, right)}
    except Exception as error:
        ok = False
        detail = {"error": str(error)}
    cases.append({
        "case": "AC1 MCP-closed task reads back identically over CLI JSON",
        "ac": "AC1",
        "status": "PASS" if ok else "FAIL",
        "detail": detail,
    })


def g2_mcp_journey(cases, oracle, candidate, work_root):
    oracle_dir = fresh_copy(work_root / "g2-oracle")
    candidate_dir = fresh_copy(work_root / "g2-candidate")
    calls = [
        ("create", "task_create", {"title": "Probe task"}),
        ("decision-list-empty", "decision_list", {}),
        ("ask", "task_ask", {"id": "TASK-1", "body": "Which store?"}),
        ("answer", "task_answer", {"id": "TASK-1", "number": 1, "body": "Shared store."}),
        ("promote", "task_promote_answer", {"id": "TASK-1", "number": 1}),
        ("decision-list", "decision_list", {}),
        ("delete-active", "task_delete", {"id": "TASK-1"}),
        ("archive", "task_archive", {"id": "TASK-1"}),
        ("delete", "task_delete", {"id": "TASK-1"}),
        ("view-missing", "task_view", {"id": "TASK-1"}),
    ]
    oracle_results = run_mcp_journey(oracle, oracle_dir, calls)
    candidate_results = run_mcp_journey(candidate, candidate_dir, calls)
    for key, tool, _arguments in calls:
        left = normalize(oracle_results[key], oracle_dir)
        right = normalize(candidate_results[key], candidate_dir)
        ok = left == right
        cases.append({
            "case": f"G2 MCP {tool} ({key}) matches the oracle",
            "ac": "AC1",
            "status": "PASS" if ok else "FAIL",
            "detail": {"match": True, "tool": tool} if ok
            else {"diff": diff_excerpt(left, right)},
        })
    oracle_tree = snapshot_tree(oracle_dir, oracle_dir)
    candidate_tree = snapshot_tree(candidate_dir, candidate_dir)
    tree_ok = oracle_tree == candidate_tree
    cases.append({
        "case": "G2 MCP resulting file trees match the oracle",
        "ac": "AC1",
        "status": "PASS" if tree_ok else "FAIL",
        "detail": {"match": True} if tree_ok
        else {"diff": diff_excerpt(oracle_tree, candidate_tree)},
    })


def discovery_session(binary, project_dir):
    session = McpSession(binary, project_dir)
    init = session.initialize()
    tools = session.request("tools/list", {})
    resources = session.request("resources/list", {})
    prompts = session.request("prompts/list", {})
    templates = session.request("resources/templates/list", {})
    overview = session.request("resources/read", {"uri": "backlog://workflow/overview"})
    guide = session.call_tool("get_backlog_instructions", {})
    session.close()
    return {
        "initialize": init.get("result"),
        "tools": tools.get("result", {}).get("tools"),
        "resources": resources.get("result", {}).get("resources"),
        "prompts": prompts.get("result"),
        "templates": templates.get("result"),
        "overview": overview.get("result"),
        "guide": guide,
    }


def ac2_discovery(cases, oracle, candidate, work_root):
    oracle_dir = fresh_copy(work_root / "ac2-oracle")
    candidate_dir = fresh_copy(work_root / "ac2-candidate")
    oracle_disc = discovery_session(oracle, oracle_dir)
    candidate_disc = discovery_session(candidate, candidate_dir)

    init_ok = oracle_disc["initialize"] == candidate_disc["initialize"]
    cases.append({
        "case": "AC2 MCP initialize announces identical protocol, capabilities, serverInfo and instructions",
        "ac": "AC2",
        "status": "PASS" if init_ok else "FAIL",
        "detail": {"serverInfo": candidate_disc["initialize"]["serverInfo"],
                   "capabilities": candidate_disc["initialize"]["capabilities"],
                   "protocolVersion": candidate_disc["initialize"]["protocolVersion"]}
        if init_ok else {"diff": diff_excerpt(oracle_disc["initialize"], candidate_disc["initialize"])},
    })

    oracle_tools = {tool["name"]: tool for tool in oracle_disc["tools"]}
    candidate_tools = {tool["name"]: tool for tool in candidate_disc["tools"]}
    baseline_names = list(oracle_tools)
    extras = sorted(set(candidate_tools) - set(oracle_tools))
    missing = sorted(set(oracle_tools) - set(candidate_tools))
    mismatched = [
        name for name in baseline_names
        if name in candidate_tools and oracle_tools[name] != candidate_tools[name]
    ]
    candidate_order = [tool["name"] for tool in candidate_disc["tools"]]
    baseline_subsequence = [name for name in candidate_order if name in oracle_tools]
    order_preserved = baseline_subsequence == baseline_names
    tools_ok = not missing and not mismatched and order_preserved
    cases.append({
        "case": "AC2 MCP tools/list baseline matches the oracle; Hodei extensions are an announced superset",
        "ac": "AC2",
        "status": "PASS" if tools_ok else "FAIL",
        "detail": {
            "oracle_count": len(oracle_tools),
            "candidate_count": len(candidate_tools),
            "extensions": extras,
            "missing_baseline": missing,
            "mismatched_baseline": mismatched,
            "baseline_order_preserved": order_preserved,
        },
    })

    catalog = json.loads((REPO / "crates/hodei-boards/assets/mcp/tools.json").read_text(encoding="utf-8"))
    catalog_names = [tool["name"] for tool in catalog["tools"]]
    catalog_ok = sorted(catalog_names) == sorted(candidate_tools) and len(catalog_names) == len(candidate_tools)
    cases.append({
        "case": "AC2 candidate tools.json contract matches the announced MCP surface",
        "ac": "AC2",
        "status": "PASS" if catalog_ok else "FAIL",
        "detail": {"contract_count": len(catalog_names), "announced_count": len(candidate_tools)}
        if catalog_ok else {"diff": diff_excerpt(sorted(catalog_names), sorted(candidate_tools))},
    })

    for key, label in [
        ("resources", "AC2 MCP resources/list matches the oracle"),
        ("prompts", "AC2 MCP prompts/list stays empty like the oracle"),
        ("templates", "AC2 MCP resources/templates/list stays empty like the oracle"),
        ("overview", "AC2 MCP resources/read overview matches the oracle"),
    ]:
        left = normalize(oracle_disc[key], oracle_dir)
        right = normalize(candidate_disc[key], candidate_dir)
        ok = left == right
        cases.append({
            "case": label, "ac": "AC2",
            "status": "PASS" if ok else "FAIL",
            "detail": {"match": True} if ok else {"diff": diff_excerpt(left, right)},
        })

    left = normalize(oracle_disc["guide"], oracle_dir)
    right = normalize(candidate_disc["guide"], candidate_dir)
    guide_ok = left == right
    cases.append({
        "case": "AC2 MCP get_backlog_instructions overview matches the oracle",
        "ac": "AC2",
        "status": "PASS" if guide_ok else "FAIL",
        "detail": {"match": True} if guide_ok else {"diff": diff_excerpt(left, right)},
    })

    for guide in ["--list", "overview", "task-creation", "task-execution", "task-finalization"]:
        args = ["instructions", guide]
        compare_step(
            cases, "AC2", f"AC2 CLI instructions {guide} matches the oracle",
            run_cli(oracle, oracle_dir, args),
            run_cli(candidate, candidate_dir, args),
            oracle_dir, candidate_dir,
        )

    oracle_version = run_cli(oracle, oracle_dir, ["--version"])
    candidate_version = run_cli(candidate, candidate_dir, ["--version"])
    oracle_id_ok = re.fullmatch(r"1\.57\.4\n?", oracle_version["stdout"]) is not None
    candidate_id_ok = re.fullmatch(
        r"hodei-boards 0\.1\.0 \(revision [0-9a-f]+(?:-dirty)?, profile [a-z]+\)\n?",
        candidate_version["stdout"],
    ) is not None
    cases.append({
        "case": "AC2 CLI --version identifies each provider (MCP serverInfo is the compat identity)",
        "ac": "AC2",
        "status": "PASS" if (oracle_id_ok and candidate_id_ok) else "FAIL",
        "detail": {
            "oracle": oracle_version["stdout"].strip(),
            "candidate": candidate_version["stdout"].strip(),
            "mcp_serverInfo": candidate_disc["initialize"]["serverInfo"],
        },
    })

    oracle_help = run_cli(oracle, oracle_dir, ["--help"])["stdout"]
    candidate_help = run_cli(candidate, candidate_dir, ["--help"])["stdout"]
    help_ok = (
        "Usage: backlog" in oracle_help
        and "extension export" not in oracle_help
        and "hodei-boards" in candidate_help
        and "extension export" in candidate_help
    )
    cases.append({
        "case": "AC2 CLI --help identifies the provider and the extension surface only on the candidate",
        "ac": "AC2",
        "status": "PASS" if help_ok else "FAIL",
        "detail": {
            "oracle_usage": oracle_help.splitlines()[0] if oracle_help.splitlines() else "",
            "candidate_has_extension": "extension export" in candidate_help,
            "oracle_has_extension": "extension export" in oracle_help,
        },
    })

    empty_oracle = work_root / "ac2-empty-oracle"
    empty_candidate = work_root / "ac2-empty-candidate"
    for path in (empty_oracle, empty_candidate):
        if path.exists():
            shutil.rmtree(path)
        path.mkdir(parents=True)
    oracle_empty = discovery_session(oracle, empty_oracle)
    candidate_empty = discovery_session(candidate, empty_candidate)
    left = normalize(oracle_empty["resources"], empty_oracle)
    right = normalize(candidate_empty["resources"], empty_candidate)
    empty_tools_ok = oracle_empty["tools"] == candidate_empty["tools"]
    empty_ok = empty_tools_ok and left == right
    cases.append({
        "case": "AC2 MCP init-required fallback in an empty directory matches the oracle",
        "ac": "AC2",
        "status": "PASS" if empty_ok else "FAIL",
        "detail": {"oracle_tools": oracle_empty["tools"], "candidate_tools": candidate_empty["tools"],
                   "oracle_resources": left, "candidate_resources": right}
        if empty_ok else {"diff": diff_excerpt(
            {"tools": oracle_empty["tools"], "resources": left},
            {"tools": candidate_empty["tools"], "resources": right})},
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


def extension_export(candidate, project_dir):
    return run_cli(candidate, project_dir, [
        "extension", "export", "1",
        "--account", "acme", "--source-id", "home-repo", "--json",
    ])


def ac3_extension_absence(cases, candidate, work_root):
    # Conventional provider file: no hodei block at all.
    conventional = fresh_copy(work_root / "ac3-conventional")
    created = run_cli(candidate, conventional, [
        "task", "create", "Conventional task", "--ac", "Works", "--plain",
    ])
    task_rel = "backlog/tasks/task-1 - Conventional-task.md"
    task_path = conventional / task_rel
    content_after_create = task_path.read_text(encoding="utf-8") if task_path.is_file() else ""
    digest_after_create = hashlib.sha256(task_path.read_bytes()).hexdigest() if task_path.is_file() else ""
    exported = extension_export(candidate, conventional)
    try:
        document = json.loads(exported["stdout"])
        absent_ok = (
            exported["returncode"] == 0
            and document["extension"]["status"] == "absent"
            and document["identityResolution"]["status"] == "ambiguous"
            and "does not persist" in document["identityResolution"]["reason"]
        )
        absent_detail = {
            "extension_status": document["extension"]["status"],
            "identityResolution": document["identityResolution"],
        }
    except Exception as error:
        absent_ok = False
        absent_detail = {"error": str(error), "export": exported}
    digest_after_export = hashlib.sha256(task_path.read_bytes()).hexdigest() if task_path.is_file() else ""
    cases.append({
        "case": "AC3 extension export reports absence without a hodei block (conventional provider)",
        "ac": "AC3",
        "status": "PASS" if absent_ok else "FAIL",
        "detail": absent_detail,
    })
    cases.append({
        "case": "AC3 extension export is read-only: the task file authority is unchanged",
        "ac": "AC3",
        "status": "PASS" if digest_after_create == digest_after_export else "FAIL",
        "detail": {"sha256_before": digest_after_create, "sha256_after_export": digest_after_export},
    })
    edited = run_cli(candidate, conventional, [
        "task", "edit", "TASK-1", "--check-ac", "1", "--status", "Done", "--plain",
    ])
    content_after_edit = task_path.read_text(encoding="utf-8") if task_path.is_file() else ""
    view = run_cli(candidate, conventional, ["task", "view", "TASK-1", "--json"])
    try:
        final_task = json.loads(view["stdout"])["task"]
        journey_ok = (
            created["returncode"] == 0
            and edited["returncode"] == 0
            and "hodei:" not in content_after_create
            and "hodei:" not in content_after_edit
            and final_task["status"] == "Done"
            and final_task["acceptanceCriteria"][0]["checked"] is True
        )
        journey_detail = {
            "status": final_task["status"],
            "acceptanceCriteria": final_task["acceptanceCriteria"],
            "has_hodei_block": "hodei:" in content_after_edit,
        }
    except Exception as error:
        journey_ok = False
        journey_detail = {"error": str(error), "edited": edited, "view": view}
    cases.append({
        "case": "AC3 absence of extension does not block the compatible journey nor change authority",
        "ac": "AC3",
        "status": "PASS" if journey_ok else "FAIL",
        "detail": journey_detail,
    })

    # Unknown extension version: preserved verbatim, never interpreted.
    unknown = fresh_copy(work_root / "ac3-unknown")
    unknown_path = unknown / "backlog/tasks/task-1 - Original.md"
    unknown_path.write_text(UNKNOWN_VERSION_TASK, encoding="utf-8")
    digest_unknown_before = hashlib.sha256(unknown_path.read_bytes()).hexdigest()
    unknown_export = extension_export(candidate, unknown)
    digest_unknown_after = hashlib.sha256(unknown_path.read_bytes()).hexdigest()
    try:
        document = json.loads(unknown_export["stdout"])
        raw = document["extension"]["rawPreserved"]
        unknown_ok = (
            unknown_export["returncode"] == 0
            and document["extension"]["status"] == "unknown-version-preserved"
            and "schemaVersion: 2" in raw
            and "owner: attacker" not in unknown_export["stdout"]
            and "admin" not in unknown_export["stdout"]
        )
        unknown_detail = {
            "extension_status": document["extension"]["status"],
            "rawPreserved_excerpt": raw[:400],
        }
    except Exception as error:
        unknown_ok = False
        unknown_detail = {"error": str(error), "export": unknown_export}
    cases.append({
        "case": "AC3 unknown extension version is preserved and redacted, never interpreted as authority",
        "ac": "AC3",
        "status": "PASS" if unknown_ok else "FAIL",
        "detail": unknown_detail,
    })
    cases.append({
        "case": "AC3 unknown-version export leaves the task file byte-identical",
        "ac": "AC3",
        "status": "PASS" if digest_unknown_before == digest_unknown_after else "FAIL",
        "detail": {"sha256_before": digest_unknown_before, "sha256_after_export": digest_unknown_after},
    })
    unknown_edit = run_cli(candidate, unknown, ["task", "edit", "1", "--status", "In Progress"])
    unknown_after = unknown_path.read_text(encoding="utf-8")
    cases.append({
        "case": "AC3 baseline edit succeeds and keeps the unknown extension block verbatim",
        "ac": "AC3",
        "status": "PASS" if (
            unknown_edit["returncode"] == 0
            and "schemaVersion: 2" in unknown_after
            and "owner: attacker" in unknown_after
        ) else "FAIL",
        "detail": {"edit_returncode": unknown_edit["returncode"],
                   "block_preserved": "schemaVersion: 2" in unknown_after},
    })

    # Valid extension: resolves on export and survives baseline edits.
    valid = fresh_copy(work_root / "ac3-valid")
    valid_path = valid / "backlog/tasks/task-1 - Original.md"
    valid_path.write_text(VALID_EXTENSION_TASK, encoding="utf-8")
    valid_export = extension_export(candidate, valid)
    try:
        document = json.loads(valid_export["stdout"])
        scope_key = document["identityResolution"]["evidenceScopeKey"]
        valid_ok = (
            valid_export["returncode"] == 0
            and document["identityResolution"]["status"] == "resolved"
            and scope_key == "acme/home-repo/TASK-1/inc-01"
        )
        valid_detail = {"status": document["identityResolution"]["status"], "evidenceScopeKey": scope_key}
    except Exception as error:
        valid_ok = False
        valid_detail = {"error": str(error), "export": valid_export}
    cases.append({
        "case": "AC3 valid extension resolves its identity scope on export",
        "ac": "AC3",
        "status": "PASS" if valid_ok else "FAIL",
        "detail": valid_detail,
    })
    valid_edit = run_cli(candidate, valid, ["task", "edit", "1", "--status", "In Progress"])
    valid_after = valid_path.read_text(encoding="utf-8")
    cases.append({
        "case": "AC3 baseline edit preserves a valid extension block",
        "ac": "AC3",
        "status": "PASS" if (
            valid_edit["returncode"] == 0
            and "incarnation: 'inc-01'" in valid_after
            and "sourceId: 'home-repo'" in valid_after
        ) else "FAIL",
        "detail": {"edit_returncode": valid_edit["returncode"],
                   "identity_preserved": "incarnation: 'inc-01'" in valid_after},
    })


SUITES = [
    ("mcp_stdio", "AC2", ["cargo", "test", "-p", "hodei-boards", "--test", "mcp_stdio", "--offline"]),
    ("extension", "AC3", ["cargo", "test", "-p", "hodei-boards", "--test", "extension", "--offline"]),
    ("task_content_edit", "AC1", ["cargo", "test", "-p", "hodei-boards", "--test", "task_content_edit", "--offline"]),
    ("task_mutations", "AC1", ["cargo", "test", "-p", "hodei-boards", "--test", "task_mutations", "--offline"]),
    ("decisions_questions", "AC1", ["cargo", "test", "-p", "hodei-boards", "--test", "decisions_questions", "--offline"]),
    ("cli", "AC2", ["cargo", "test", "-p", "hodei-boards", "--test", "cli", "--offline"]),
]


def run_suites(cases):
    for name, ac, args in SUITES:
        proc = subprocess.run(
            args, cwd=str(REPO), env=clean_env(), capture_output=True, text=True, timeout=1800,
        )
        output = proc.stdout + proc.stderr
        passed = len(re.findall(r"test result: ok\.", output))
        failed_lines = [line.strip() for line in output.splitlines() if "FAILED" in line or "failures:" in line]
        ok = proc.returncode == 0
        cases.append({
            "case": f"suite {name} passes (cargo test)",
            "ac": ac,
            "status": "PASS" if ok else "FAIL",
            "detail": {"returncode": proc.returncode, "result_lines": passed,
                       "failures": failed_lines[:10]} if ok
            else {"returncode": proc.returncode, "tail": output[-3000:]},
        })


def candidate_binary():
    proc = subprocess.run(
        ["cargo", "build", "-p", "hodei-boards", "--offline"],
        cwd=str(REPO), env=clean_env(), capture_output=True, text=True, timeout=1800,
    )
    if proc.returncode != 0:
        raise RuntimeError("cargo build failed:\n" + (proc.stdout + proc.stderr)[-3000:])
    target_dir = os.environ.get("CARGO_TARGET_DIR")
    if target_dir:
        binary = Path(target_dir) / "debug" / "hodei-boards"
    else:
        binary = REPO / "target" / "debug" / "hodei-boards"
    if not binary.is_file():
        # cargo may place the binary under a workspace target dir; search once.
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
    code_diff, changed = git(["diff", "--name-only", "c4e9a76..HEAD", "--", "crates/"])
    return {
        "head": head if code == 0 else "unknown",
        "crates_changed_since_c4e9a76": changed.splitlines() if code_diff == 0 and changed else [],
    }


def main():
    started = time.time()
    oracle = find_oracle()
    if oracle is None:
        print("oracle not found (expected lab/oracle-bin under an ancestor)", file=sys.stderr)
        return 2
    candidate = candidate_binary()
    candidate_version = run_cli(candidate, REPO, ["--version"])["stdout"].strip()
    tmp_root = Path(os.environ.get("TMPDIR") or tempfile.gettempdir()) / f"hdb44-{os.getpid()}"
    tmp_root.mkdir(parents=True, exist_ok=True)
    cases = []
    try:
        ac1_cli_journey(cases, oracle, candidate, tmp_root)
        ac1_mcp_journey(cases, oracle, candidate, tmp_root)
        g2_mcp_journey(cases, oracle, candidate, tmp_root)
        ac2_discovery(cases, oracle, candidate, tmp_root)
        ac3_extension_absence(cases, candidate, tmp_root)
        run_suites(cases)
    finally:
        # Fixture copies are evidence by snapshot inside the receipt; the
        # working copies themselves are removed after the verdicts freeze.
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
                     + "); the served API functions are covered by the AC1/AC2 routes above.",
        },
        {
            "case": "interactive TUI journeys over PTY (mouse, resize, signals)",
            "status": "NOT_RUN",
            "cause": "No verified interactive PTY harness in this sandbox; "
                     "non-interactive pipe paths are covered by the fresh suites "
                     "(tui unit tests via the cli suite and HDB-43 matrix NOT_RUN-4).",
        },
    ]

    counts = {"PASS": 0, "FAIL": 0, "NOT_RUN": len(not_run)}
    verdicts = {}
    for ac in ("AC1", "AC2", "AC3"):
        ac_cases = [case for case in cases if case["ac"] == ac]
        verdicts[ac] = "FAIL" if any(c["status"] == "FAIL" for c in ac_cases) else "PASS"
    for case in cases:
        counts[case["status"]] = counts.get(case["status"], 0) + 1

    receipt = {
        "task": "HDB-44 [Agent Skills][A02] Demostrar interoperabilidad de las skills sin cambiar autoridad",
        "candidate": {
            "version": candidate_version,
            "binary": str(candidate),
            "sha256": sha256_file(candidate),
            "git": git_identity(),
        },
        "oracle": {
            "path": str(oracle),
            "sha256": sha256_file(oracle),
            "lock": (REPO / "compat/oracle.lock").read_text(encoding="utf-8").splitlines()[:12],
        },
        "tmp_root": str(tmp_root),
        "cases": cases,
        "counts": counts,
        "ac_verdicts": verdicts,
        "not_run": not_run,
        "adopted_evidence": [
            "HDB-43 matrix (compat/agent-skills-matrix.md @ c28fa3a): 45/45 MCP contract-vs-dispatch and fresh CLI suites on c4e9a76; crates/ identity vs c4e9a76 recorded in candidate.git.",
            "HDB-17 receipt (ae5b1f9, 31 tools): historical differential adopted for baseline handlers; its count is superseded fresh here (oracle 31 vs candidate 45, baseline entries equal).",
            "HDB-28 parity receipt (292 surfaces): adopted for historical surfaces not re-driven by this journey; no code path under test changed identity beyond the G2 test addition.",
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
