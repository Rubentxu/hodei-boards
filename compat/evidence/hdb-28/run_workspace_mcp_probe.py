#!/usr/bin/env python3
"""Runtime probe for the 13 workspace-scope MCP tools (HDB-28 continuation).

Builds identical multiproyecto fixtures (alpha/beta/gone under a root with
backlog-workspace.yml) for the pinned oracle and the candidate, then drives
both over stdio MCP (`mcp start` with cwd at the workspace root, the same
transport the HDB-23 runner uses) and compares normalized results per tool.
Every one of the 13 tools receives at least one real call; creations feed
the later view/update/list/promote calls of the same scenario.

Usage:
  python3 run_workspace_mcp_probe.py --oracle-bin <bin> --candidate-bin <bin> \
      --out workspace-mcp-probe.json
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import Any

ISO_TS = re.compile(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z")
DISPLAY_TS = re.compile(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2} \(UTC\)")
DOC_ID = re.compile(r"DOC-\d+", re.IGNORECASE)
DECISION_ID = re.compile(r"DECISION-\d+", re.IGNORECASE)

WORKSPACE_TOOLS = [
    "workspace_list_projects",
    "workspace_project_tools",
    "workspace_project_call",
    "workspace_decision_promote",
    "get_backlog_instructions",
    "workspace_document_list",
    "workspace_document_view",
    "workspace_document_create",
    "workspace_document_update",
    "workspace_decision_list",
    "workspace_decision_view",
    "workspace_decision_create",
    "workspace_decision_update",
]


def normalize(value: Any, root: Path) -> Any:
    if isinstance(value, str):
        text = value.replace(str(root), "<ROOT>")
        text = ISO_TS.sub("<TS>", text)
        text = DISPLAY_TS.sub("<TS>", text)
        return text.rstrip("\n")
    if isinstance(value, list):
        return [normalize(item, root) for item in value]
    if isinstance(value, dict):
        return {key: normalize(item, root) for key, item in value.items()}
    return value


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def tool_text(result: dict[str, Any]) -> str:
    content = result.get("content") or []
    return "\n".join(
        part.get("text", "") for part in content if isinstance(part, dict) and part.get("type") == "text"
    )


TASK_TEMPLATE = """---
id: {task_id}
title: {title}
status: {status}
assignee: []
created_date: '2026-01-01T00:00:00Z'
updated_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: []
references: []
documentation: []
---
## Description

{title} body.
"""


def make_project(root: Path, folder: str, project_name: str, statuses: list[str], tasks: list[tuple[str, str, str]]) -> None:
    project = root / folder
    for sub in ("tasks", "drafts", "docs", "decisions", "milestones", "archive/tasks", "archive/docs", "archive/decisions"):
        (project / "backlog" / sub).mkdir(parents=True, exist_ok=True)
    status_list = ", ".join(statuses)
    (project / "backlog/config.yml").write_text(
        f"project_name: {project_name}\nstatuses: [{status_list}]\n", encoding="utf-8"
    )
    for task_id, title, status in tasks:
        slug = re.sub(r"[^a-zA-Z0-9]+", "-", title).strip("-")
        (project / "backlog/tasks" / f"{task_id.lower()} - {slug}.md").write_text(
            TASK_TEMPLATE.format(task_id=task_id, title=title, status=status), encoding="utf-8"
        )


def make_workspace(root: Path) -> Path:
    root.mkdir(parents=True, exist_ok=True)
    make_project(root, "a", "Alpha", ["Open", "Review", "Done"], [("TASK-1", "Review page", "Review")])
    make_project(root, "b", "Beta", ["Open", "Done"], [("TASK-1", "Ship beta", "Open")])
    (root / "backlog-workspace.yml").write_text(
        "projects:\n  alpha: {path: a}\n  beta: {name: Bee, path: b}\n  gone: {path: missing}\n",
        encoding="utf-8",
    )
    return root


class McpClient:
    """Persistent stdio MCP driver: one process, request/response by id."""

    def __init__(self, binary: Path, cwd: Path) -> None:
        self.proc = subprocess.Popen(
            [str(binary), "mcp", "start"],
            cwd=str(cwd),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env={"PATH": "/usr/bin:/bin:/usr/local/bin", "HOME": str(Path.home())},
        )
        self.next_id = 1
        self.pending: dict[int, Any] = {}
        self.lock = threading.Lock()
        self.reader = threading.Thread(target=self._read_loop, daemon=True)
        self.reader.start()
        init = self.call_raw(
            "initialize",
            {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "hdb28-probe", "version": "0"}},
        )
        self.initialize_result = init.get("result", {})
        self._send({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})

    def _read_loop(self) -> None:
        assert self.proc.stdout is not None
        for line in self.proc.stdout:
            line = line.strip()
            if not line:
                continue
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                continue
            msg_id = message.get("id")
            if isinstance(msg_id, int):
                self.pending[msg_id] = message

    def _send(self, payload: dict[str, Any]) -> None:
        assert self.proc.stdin is not None
        self.proc.stdin.write(json.dumps(payload) + "\n")
        self.proc.stdin.flush()

    def call_raw(self, method: str, params: dict[str, Any]) -> dict[str, Any]:
        with self.lock:
            request_id = self.next_id
            self.next_id += 1
        self._send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        deadline = time.time() + 30
        while time.time() < deadline:
            with self.lock:
                if request_id in self.pending:
                    return self.pending.pop(request_id)
            time.sleep(0.02)
        raise TimeoutError(f"MCP {method}#{request_id} timed out")

    def call_tool(self, name: str, arguments: dict[str, Any] | None = None) -> dict[str, Any]:
        response = self.call_raw("tools/call", {"name": name, "arguments": arguments or {}})
        return response.get("result", {"rpc_error": response.get("error")})

    def close(self) -> None:
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
            self.proc.wait(timeout=10)
        except Exception:
            self.proc.kill()


def find_id(result: dict[str, Any], pattern: re.Pattern[str], root: Path, folder: str, marker: str) -> str | None:
    structured_id = (result.get("structuredContent") or {}).get("id")
    if isinstance(structured_id, str) and pattern.fullmatch(structured_id):
        return structured_id
    match = pattern.search(tool_text(result))
    if match:
        return match.group(0)
    for path in sorted((root / folder).rglob("*.md")):
        if marker in path.read_text(encoding="utf-8", errors="replace"):
            stem_id = pattern.search(path.name)
            if stem_id:
                return stem_id.group(0)
            front = pattern.search(path.read_text(encoding="utf-8", errors="replace"))
            if front:
                return front.group(0)
    return None


def file_listing(root: Path) -> list[str]:
    return sorted(
        str(path.relative_to(root))
        for path in root.rglob("*.md")
        if path.is_file() and ".git" not in path.parts
    )


def run_scenario(binary: Path, root: Path) -> dict[str, Any]:
    make_workspace(root)
    obs: dict[str, Any] = {"steps": {}}
    client = McpClient(binary, root)
    try:
        obs["initialize_server_info"] = client.initialize_result.get("serverInfo")
        tools = client.call_raw("tools/list", {}).get("result", {}).get("tools", [])
        obs["tools_list_names"] = sorted(tool.get("name") for tool in tools)
        obs["tools_list_workspace_schemas"] = {
            tool.get("name"): tool.get("inputSchema")
            for tool in tools
            if tool.get("name") in WORKSPACE_TOOLS
        }

        def step(name: str, result: dict[str, Any]) -> dict[str, Any]:
            raw_text = tool_text(result)
            try:
                parsed_text = json.loads(raw_text)
            except (json.JSONDecodeError, TypeError):
                parsed_text = None
            # JSON texts are compared as parsed values: raw key order in the
            # serialized payload is not part of the contract.
            text_value = normalize(parsed_text, root) if isinstance(parsed_text, (dict, list)) else normalize(raw_text, root)
            record = {
                "is_error": result.get("isError"),
                "text": text_value,
                "structured": normalize(result.get("structuredContent"), root),
            }
            obs["steps"][name] = record
            return result

        step("get_backlog_instructions", client.call_tool("get_backlog_instructions", {}))
        listed = step("workspace_list_projects", client.call_tool("workspace_list_projects", {}))
        obs["steps"]["workspace_list_projects"]["text_parsed"] = normalize(json.loads(tool_text(listed)), root)
        project_tools = step(
            "workspace_project_tools", client.call_tool("workspace_project_tools", {"projectId": "alpha"})
        )
        alpha_tools = project_tools.get("structuredContent", {}).get("tools", [])
        obs["project_tools_names"] = [tool.get("name") for tool in alpha_tools]
        step(
            "workspace_project_call_task_list",
            client.call_tool("workspace_project_call", {"projectId": "alpha", "tool": "task_list", "arguments": {}}),
        )
        step(
            "workspace_project_call_gone",
            client.call_tool("workspace_project_call", {"projectId": "gone", "tool": "task_list", "arguments": {}}),
        )

        created_doc = step(
            "workspace_document_create",
            client.call_tool(
                "workspace_document_create", {"title": "Probe Doc", "content": "Probe body v1"}
            ),
        )
        doc_id = find_id(created_doc, DOC_ID, root, "backlog/docs", "Probe Doc") or "DOC-1"
        obs["captured_doc_id"] = doc_id
        step("workspace_document_list", client.call_tool("workspace_document_list", {}))
        step("workspace_document_view", client.call_tool("workspace_document_view", {"id": doc_id}))
        step(
            "workspace_document_update",
            client.call_tool(
                "workspace_document_update", {"id": doc_id, "content": "Probe body v2"}
            ),
        )
        step(
            "workspace_document_view_after_update",
            client.call_tool("workspace_document_view", {"id": doc_id}),
        )

        created_decision = step(
            "workspace_decision_create",
            client.call_tool(
                "workspace_decision_create",
                {"title": "Probe Choice", "context": "ctx v1", "decision": "dec v1", "consequences": "cons v1"},
            ),
        )
        decision_id = find_id(created_decision, DECISION_ID, root, "backlog/decisions", "Probe Choice") or "decision-1"
        obs["captured_decision_id"] = decision_id
        step("workspace_decision_list", client.call_tool("workspace_decision_list", {}))
        step("workspace_decision_view", client.call_tool("workspace_decision_view", {"id": decision_id}))
        step(
            "workspace_decision_update",
            client.call_tool("workspace_decision_update", {"id": decision_id, "context": "ctx v2"}),
        )
        step(
            "workspace_decision_view_after_update",
            client.call_tool("workspace_decision_view", {"id": decision_id}),
        )

        beta_decision = step(
            "workspace_project_call_beta_decision_create",
            client.call_tool(
                "workspace_project_call",
                {"projectId": "beta", "tool": "decision_create", "arguments": {"title": "Move Me"}},
            ),
        )
        beta_id = find_id(beta_decision, DECISION_ID, root, "b/backlog/decisions", "Move Me")
        obs["captured_beta_decision_id"] = beta_id
        promoted = step(
            "workspace_decision_promote",
            client.call_tool("workspace_decision_promote", {"projectId": "beta", "id": beta_id or ""}),
        )
        obs["promote_source_gone"] = (
            not any((root / "b/backlog/decisions").glob(f"{beta_id}*.md")) if beta_id else None
        )
        obs["promote_is_error"] = promoted.get("isError")
        step("workspace_decision_list_final", client.call_tool("workspace_decision_list", {}))
    finally:
        client.close()
    obs["file_listing"] = file_listing(root)
    return obs


TOOL_STEPS: dict[str, list[str]] = {
    "get_backlog_instructions": ["get_backlog_instructions"],
    "workspace_list_projects": ["workspace_list_projects"],
    "workspace_project_tools": ["workspace_project_tools"],
    "workspace_project_call": [
        "workspace_project_call_task_list",
        "workspace_project_call_gone",
        "workspace_project_call_beta_decision_create",
    ],
    "workspace_document_create": ["workspace_document_create"],
    "workspace_document_list": ["workspace_document_list"],
    "workspace_document_view": ["workspace_document_view", "workspace_document_view_after_update"],
    "workspace_document_update": ["workspace_document_update"],
    "workspace_decision_create": ["workspace_decision_create"],
    "workspace_decision_list": ["workspace_decision_list", "workspace_decision_list_final"],
    "workspace_decision_view": ["workspace_decision_view", "workspace_decision_view_after_update"],
    "workspace_decision_update": ["workspace_decision_update"],
    "workspace_decision_promote": ["workspace_decision_promote"],
}

EXPECTED_ERROR_STEPS = {"workspace_project_call_gone"}


def tool_verdict(tool: str, oracle: dict[str, Any], candidate: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    detail: dict[str, Any] = {"steps": TOOL_STEPS[tool], "in_tools_list": {
        "oracle": tool in oracle.get("tools_list_names", []),
        "candidate": tool in candidate.get("tools_list_names", []),
    }}
    ok = detail["in_tools_list"]["oracle"] and detail["in_tools_list"]["candidate"]
    for step_name in TOOL_STEPS[tool]:
        o_step = oracle["steps"].get(step_name)
        c_step = candidate["steps"].get(step_name)
        same = o_step == c_step
        detail[step_name] = {"match": same}
        if step_name not in EXPECTED_ERROR_STEPS and (c_step or {}).get("is_error"):
            detail[step_name]["candidate_is_error"] = True
            ok = False
        if not same:
            ok = False
    if tool == "workspace_project_tools":
        same_names = oracle.get("project_tools_names") == candidate.get("project_tools_names")
        detail["project_tools_names_match"] = same_names
        ok = ok and same_names
    if tool == "workspace_decision_promote":
        same_gone = oracle.get("promote_source_gone") == candidate.get("promote_source_gone") == True
        detail["promote_source_gone"] = {
            "oracle": oracle.get("promote_source_gone"),
            "candidate": candidate.get("promote_source_gone"),
        }
        ok = ok and same_gone
    return ("PASS" if ok else "FAIL"), detail


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--oracle-bin", required=True)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--keep-work", action="store_true")
    args = parser.parse_args()

    work = Path(tempfile.mkdtemp(prefix="hdb28-workspace-probe-"))
    try:
        oracle = run_scenario(Path(args.oracle_bin), work / "oracle")
        candidate = run_scenario(Path(args.candidate_bin), work / "candidate")
    finally:
        if not args.keep_work:
            shutil.rmtree(work, ignore_errors=True)

    tools: dict[str, Any] = {}
    for tool in WORKSPACE_TOOLS:
        verdict, detail = tool_verdict(tool, oracle, candidate)
        tools[tool] = {"surface_id": f"MCP-TOOL-WS-{tool}", "verdict": verdict, "detail": detail}
        print(f"[{verdict}] {tool}")

    report = {
        "schema": "hodei-boards/hdb28-workspace-mcp-probe@1",
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "transport": "MCP stdio (`mcp start`, cwd = workspace root with backlog-workspace.yml; same driver as compat/runner/hdb23_receipt.py)",
        "oracle": {"binary": args.oracle_bin, "sha256": sha256_file(Path(args.oracle_bin))},
        "candidate": {"binary": args.candidate_bin, "sha256": sha256_file(Path(args.candidate_bin))},
        "tools": tools,
        "summary": {
            "total": len(tools),
            "pass": sum(1 for entry in tools.values() if entry["verdict"] == "PASS"),
            "fail": sum(1 for entry in tools.values() if entry["verdict"] == "FAIL"),
            "fail_tools": [name for name, entry in tools.items() if entry["verdict"] == "FAIL"],
        },
        "effects_match": oracle.get("file_listing") == candidate.get("file_listing"),
        "oracle_run": oracle,
        "candidate_run": candidate,
    }
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    print(json.dumps(report["summary"], indent=2))
    print("effects_match:", report["effects_match"])
    return 0 if report["summary"]["fail"] == 0 else 1


if __name__ == "__main__":
    sys.exit(main())




