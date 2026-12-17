#!/usr/bin/env python3
"""HDB-23 (PAR-17) differential evidence runner.

Builds identical multiproyecto fixtures for the pinned oracle and the
candidate, then runs the same CLI, MCP stdio, HTTP/SSE and Web
scenarios against both and compares normalized observable results.
World-facing state (paths, timestamps) is normalized before comparing;
file trees left by promotions are compared semantically (parsed
frontmatter plus body), never by frontmatter key order.
"""

from __future__ import annotations

import argparse
import hashlib
import http.client
import json
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_OUTPUT = REPO_ROOT / "compat/evidence/hdb-23/receipt.json"
ISO_TS = re.compile(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z")
DISPLAY_TS = re.compile(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2} \(UTC\)")

CASES: list[dict[str, Any]] = []


def record(ac: str, case: str, status: str, detail: Any = None) -> None:
    CASES.append({"ac": ac, "case": case, "status": status, "detail": detail})
    print(f"[{status}] AC{ac} {case}" + (f" :: {detail}" if detail else ""))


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


def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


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
    (root / "empty").mkdir(exist_ok=True)
    (root / "backlog-workspace.yml").write_text(
        "projects:\n  alpha: {path: a}\n  beta: {name: Bee, path: b}\n  gone: {path: missing}\n  empty: {path: empty}\n",
        encoding="utf-8",
    )
    return root


def run_cli(binary: Path, cwd: Path, args: list[str], timeout: float = 30.0) -> subprocess.CompletedProcess:
    return subprocess.run(
        [str(binary), *args],
        cwd=str(cwd),
        capture_output=True,
        text=True,
        timeout=timeout,
        env={"PATH": "/usr/bin:/bin:/usr/local/bin", "HOME": str(Path.home())},
    )


def compare(label_ac: str, case: str, oracle: Any, candidate: Any) -> None:
    if oracle == candidate:
        record(label_ac, case, "PASS")
    else:
        record(label_ac, case, "FAIL", {"oracle": oracle, "candidate": candidate})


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
            {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "hdb23", "version": "0"}},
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

    def call_raw(self, method: str, params: dict[str, Any], msg_id: int | None = None) -> dict[str, Any]:
        with self.lock:
            request_id = msg_id if msg_id is not None else self.next_id
            if msg_id is None:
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

    def send_only(self, name: str, arguments: dict[str, Any]) -> int:
        with self.lock:
            request_id = self.next_id
            self.next_id += 1
        self._send(
            {"jsonrpc": "2.0", "id": request_id, "method": "tools/call", "params": {"name": name, "arguments": arguments}}
        )
        return request_id

    def await_id(self, request_id: int, timeout: float = 30.0) -> dict[str, Any]:
        deadline = time.time() + timeout
        while time.time() < deadline:
            with self.lock:
                if request_id in self.pending:
                    return self.pending.pop(request_id).get("result", {})
            time.sleep(0.02)
        raise TimeoutError(f"MCP id {request_id} timed out")

    def close(self) -> None:
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
            self.proc.wait(timeout=10)
        except Exception:
            self.proc.kill()


class ServerHandle:
    def __init__(self, binary: Path, cwd: Path, port: int, oracle: bool) -> None:
        args = [str(binary), "browser", "--port", str(port)]
        if oracle:
            args += ["--no-open", "--non-interactive"]
        self.port = port
        self.base = f"http://127.0.0.1:{port}"
        self.proc = subprocess.Popen(
            args,
            cwd=str(cwd),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
            env={"PATH": "/usr/bin:/bin:/usr/local/bin", "HOME": str(Path.home())},
        )
        deadline = time.time() + 30
        while time.time() < deadline:
            try:
                with urllib.request.urlopen(self.base + "/api/workspace", timeout=2) as response:
                    if response.status == 200:
                        return
            except Exception:
                time.sleep(0.2)
        raise RuntimeError(f"server on {port} did not become ready")

    def stop(self) -> None:
        try:
            os_killpg(self.proc.pid, signal.SIGTERM)
            self.proc.wait(timeout=5)
        except Exception:
            try:
                os_killpg(self.proc.pid, signal.SIGKILL)
            except Exception:
                pass


def os_killpg(pid: int, sig: int) -> None:
    import os

    os.killpg(pid, sig)


def http_json(base: str, method: str, path: str, body: Any = None) -> tuple[int, Any]:
    data = json.dumps(body).encode() if body is not None else None
    request = urllib.request.Request(base + path, data=data, method=method, headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=15) as response:
            raw = response.read().decode("utf-8")
            return response.status, json.loads(raw) if raw else None
    except urllib.error.HTTPError as error:
        raw = error.read().decode("utf-8")
        try:
            return error.code, json.loads(raw)
        except json.JSONDecodeError:
            return error.code, raw


class SseConsumer:
    """Persistent SSE consumer over a raw socket with chunk buffering."""

    def __init__(self, port: int, path: str = "/workspace/api/record-events") -> None:
        self.sock = socket.create_connection(("127.0.0.1", port), timeout=10)
        self.sock.settimeout(0.25)
        request = f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n"
        self.sock.sendall(request.encode())
        self.buffer = b""
        self.headers = ""
        self.headers_done = False
        self.events: list[str] = []
        self.eof = False
        self._read_until(b"\r\n\r\n", timeout=10)
        header_bytes, self.buffer = self.buffer.split(b"\r\n\r\n", 1)
        self.headers = header_bytes.decode("utf-8", "replace")
        self.headers_done = True

    def _read_until(self, marker: bytes, timeout: float) -> None:
        deadline = time.time() + timeout
        while marker not in self.buffer and time.time() < deadline and not self.eof:
            self._pump(0.25)

    def _pump(self, slice_timeout: float) -> None:
        try:
            chunk = self.sock.recv(65536)
        except socket.timeout:
            return
        except OSError:
            self.eof = True
            return
        if not chunk:
            self.eof = True
            return
        self.buffer += chunk
        if not self.headers_done:
            return
        while b"\n\n" in self.buffer:
            frame, self.buffer = self.buffer.split(b"\n\n", 1)
            self.events.append(frame.decode("utf-8", "replace"))

    def wait_for(self, needle: str, timeout: float = 10.0) -> bool:
        deadline = time.time() + timeout
        while time.time() < deadline:
            if any(needle in event for event in self.events):
                return True
            if self.eof:
                return False
            self._pump(0.25)
        return any(needle in event for event in self.events)

    def collect_quiet(self, duration: float = 0.9) -> list[str]:
        deadline = time.time() + duration
        while time.time() < deadline and not self.eof:
            self._pump(0.2)
        return list(self.events)

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass


def parse_frontmatter(text: str) -> tuple[dict[str, str], str]:
    lines = text.splitlines()
    fields: dict[str, str] = {}
    if not lines or lines[0].strip() != "---":
        return fields, text
    body_start = None
    for index in range(1, len(lines)):
        if lines[index].strip() == "---":
            body_start = index + 1
            break
        if ":" in lines[index] and not lines[index].startswith((" ", "\t")):
            key, value = lines[index].split(":", 1)
            fields[key.strip()] = value.strip().strip("'\"")
    body = "\n".join(lines[body_start:]) if body_start is not None else ""
    return fields, body.strip()


DECISION_BODY = """## Context

<!-- SECTION:CONTEXT:BEGIN -->
<!-- SECTION:CONTEXT:END -->

## Decision

<!-- SECTION:DECISION:BEGIN -->
<!-- SECTION:DECISION:END -->

## Consequences

<!-- SECTION:CONSEQUENCES:BEGIN -->
<!-- SECTION:CONSEQUENCES:END -->
"""


def run_cli_scenarios(binary: Path, root: Path) -> dict[str, Any]:
    obs: dict[str, Any] = {}
    listed = run_cli(binary, root, ["workspace", "list", "--json"])
    obs["list_json"] = {"exit": listed.returncode, "parsed": normalize(json.loads(listed.stdout), root)}
    listed_plain = run_cli(binary, root, ["workspace", "list", "--plain"])
    obs["list_plain"] = {"exit": listed_plain.returncode, "text": normalize(listed_plain.stdout, root)}

    # Alias through a symlink to the same data directory.
    link = root / "alink2"
    if not link.exists():
        link.symlink_to(root / "a", target_is_directory=True)
    (root / "alias.yml").write_text(
        "projects:\n  one: {path: a}\n  two: {path: alink2}\n", encoding="utf-8"
    )
    alias = run_cli(binary, root, ["workspace", "list", "--file", "alias.yml", "--json"])
    obs["alias"] = {"exit": alias.returncode, "parsed": normalize(json.loads(alias.stdout), root)}

    for name, content in [
        ("dup", "projects:\n  api: {path: one}\n  api: {path: two}\n"),
        ("badkey", 'projects:\n  "bad key!": {path: a}\n'),
        ("nopath", "projects:\n  x: {name: X}\n"),
        ("baddir", "backlog_directory: ../evil\nprojects:\n  a: {path: a}\n"),
    ]:
        (root / f"{name}.yml").write_text(content, encoding="utf-8")
        result = run_cli(binary, root, ["workspace", "list", "--file", f"{name}.yml", "--json"])
        obs[name] = {
            "exit": result.returncode,
            "stdout": normalize(result.stdout, root),
            "stderr": normalize(result.stderr, root),
        }

    (root / "overlap.yml").write_text(
        "backlog_directory: a/backlog\nprojects:\n  alpha: {path: a}\n", encoding="utf-8"
    )
    overlap = run_cli(binary, root, ["workspace", "doc", "list", "--file", "overlap.yml", "--plain"])
    obs["overlap"] = {"exit": overlap.returncode, "stderr": normalize(overlap.stderr, root)}

    no_selection = run_cli(binary, root, ["task", "list", "--plain"])
    obs["no_selection"] = {"exit": no_selection.returncode, "stderr": normalize(no_selection.stderr, root)}
    unknown = run_cli(binary, root, ["--workspace-project", "nope", "task", "list", "--plain"])
    obs["unknown_key"] = {"exit": unknown.returncode, "stderr": normalize(unknown.stderr, root)}
    gone = run_cli(binary, root, ["--workspace-project", "gone", "task", "list", "--plain"])
    obs["gone_key"] = {"exit": gone.returncode, "stderr": normalize(gone.stderr, root)}

    # Parallel CLI writes to two projects through separate processes.
    results: dict[str, subprocess.CompletedProcess] = {}

    def create(key: str, title: str) -> None:
        results[key] = run_cli(
            binary, root, ["--workspace-project", key, "task", "create", title, "--plain"]
        )

    threads = [
        threading.Thread(target=create, args=("alpha", "Parallel Alpha Task")),
        threading.Thread(target=create, args=("beta", "Parallel Beta Task")),
    ]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=60)
    obs["parallel_cli"] = {
        key: {"exit": result.returncode, "stdout": normalize(result.stdout, root), "stderr": normalize(result.stderr, root)}
        for key, result in sorted(results.items())
    }
    for key, folder in (("alpha", "a"), ("beta", "b")):
        listing = run_cli(binary, root, ["--workspace-project", key, "task", "list", "--plain"])
        obs[f"tasks_{key}"] = normalize(listing.stdout, root)

    doc = run_cli(binary, root, ["workspace", "doc", "create", "Team Guide"])
    obs["ws_doc_create"] = {"exit": doc.returncode, "stdout": normalize(doc.stdout, root)}
    docs = run_cli(binary, root, ["workspace", "doc", "list", "--plain"])
    obs["ws_doc_list"] = {"exit": docs.returncode, "stdout": normalize(docs.stdout, root)}

    decision = run_cli(
        binary, root, ["--workspace-project", "alpha", "decision", "create", "Use Postgres", "--plain"]
    )
    obs["decision_create"] = {"exit": decision.returncode, "stdout": normalize(decision.stdout, root)}
    promoted = run_cli(binary, root, ["workspace", "decision", "promote", "alpha", "decision-1"])
    obs["promote"] = {
        "exit": promoted.returncode,
        "stdout": normalize(promoted.stdout, root),
        "stderr": normalize(promoted.stderr, root),
    }
    moved_path = root / "backlog/decisions/decision-1 - Use-Postgres.md"
    if moved_path.exists():
        fields, body = parse_frontmatter(moved_path.read_text(encoding="utf-8"))
        if "date" in fields:
            fields["date"] = "<TS>"
        obs["promoted_file"] = {"frontmatter": fields, "body": body}
    obs["promote_source_gone"] = not (root / "a/backlog/decisions/decision-1 - Use-Postgres.md").exists()
    again = run_cli(binary, root, ["workspace", "decision", "promote", "alpha", "decision-1"])
    obs["promote_again"] = {
        "exit": again.returncode,
        "stdout": normalize(again.stdout, root),
        "stderr": normalize(again.stderr, root),
    }
    return obs


def run_pending_recovery(binary: Path, root: Path) -> dict[str, Any]:
    """Finishes a half-applied promotion left as a pending receipt."""
    source = root / "a/backlog/decisions/decision-7 - Pending choice.md"
    source.parent.mkdir(parents=True, exist_ok=True)
    content = (
        "---\nid: decision-7\ntitle: Pending choice\ndate: '2026-01-01T00:00:00Z'\n"
        f"status: proposed\n---\n{DECISION_BODY}"
    )
    source.write_text(content, encoding="utf-8")
    digest = sha256_file(source)
    ws_dir = root / "backlog/decisions"
    ws_dir.mkdir(parents=True, exist_ok=True)
    pending = (
        "---\nsource_project: alpha\nsource_decision: decision-7\nid: decision-9\n"
        "title: Pending choice\ndate: '2026-01-01T00:00:00Z'\nstatus: proposed\n"
        f"promotion_pending: {{sourceHash: {digest}, sourceFile: decision-7 - Pending choice.md}}\n"
        f"---\n{DECISION_BODY}"
    )
    (ws_dir / "decision-9 - Pending choice.md").write_text(pending, encoding="utf-8")
    result = run_cli(binary, root, ["workspace", "decision", "promote", "alpha", "decision-7"])
    obs: dict[str, Any] = {
        "exit": result.returncode,
        "stdout": normalize(result.stdout, root),
        "stderr": normalize(result.stderr, root),
        "source_gone": not source.exists(),
        "files": sorted(p.name for p in ws_dir.iterdir()),
    }
    moved = ws_dir / "decision-9 - Pending choice.md"
    if moved.exists():
        fields, body = parse_frontmatter(moved.read_text(encoding="utf-8"))
        if "date" in fields:
            fields["date"] = "<TS>"
        obs["frontmatter"] = fields
        obs["body"] = body
    return obs


def tool_text(result: dict[str, Any]) -> str:
    content = result.get("content") or []
    return "\n".join(
        part.get("text", "") for part in content if isinstance(part, dict) and part.get("type") == "text"
    )


def run_mcp_scenarios(binary: Path, root: Path) -> dict[str, Any]:
    obs: dict[str, Any] = {}
    client = McpClient(binary, root)
    try:
        obs["initialize"] = {
            "serverInfo": client.initialize_result.get("serverInfo"),
            "capabilities": client.initialize_result.get("capabilities"),
        }
        tools = client.call_raw("tools/list", {}).get("result", {}).get("tools", [])
        obs["tools_list"] = tools
        resources = client.call_raw("resources/list", {}).get("result", {}).get("resources", [])
        obs["resources_list"] = resources
        overview = client.call_raw("resources/read", {"uri": "backlog://workflow/overview"})
        obs["resource_overview"] = normalize(overview.get("result", {}), root)
        instructions = client.call_tool("get_backlog_instructions", {})
        obs["instructions_text"] = tool_text(instructions)
        listed = client.call_tool("workspace_list_projects", {})
        obs["list_projects"] = normalize(listed.get("structuredContent", {}), root)
        obs["list_projects_text_parsed"] = normalize(json.loads(tool_text(listed)), root)
        project_tools = client.call_tool("workspace_project_tools", {"projectId": "alpha"})
        tools_alpha = project_tools.get("structuredContent", {}).get("tools", [])
        obs["project_tools_names"] = [tool.get("name") for tool in tools_alpha]
        obs["project_tools_task_create_schema"] = next(
            (tool.get("inputSchema") for tool in tools_alpha if tool.get("name") == "task_create"), None
        )
        call_alpha = client.call_tool(
            "workspace_project_call", {"projectId": "alpha", "tool": "task_list", "arguments": {}}
        )
        obs["project_call_task_list"] = normalize(tool_text(call_alpha), root)
        call_gone = client.call_tool(
            "workspace_project_call", {"projectId": "gone", "tool": "task_list", "arguments": {}}
        )
        obs["project_call_gone"] = {
            "text": normalize(tool_text(call_gone), root),
            "code": (call_gone.get("structuredContent") or {}).get("code"),
            "isError": call_gone.get("isError"),
        }
        created = client.call_tool("workspace_document_create", {"title": "Mcp Doc"})
        obs["ws_document_create"] = normalize(tool_text(created), root)
        doc_list = client.call_tool("workspace_document_list", {})
        obs["ws_document_list"] = normalize(tool_text(doc_list), root)

        def decision_list_snapshot() -> dict[str, Any]:
            listed_decisions = client.call_tool("workspace_decision_list", {})
            structured = normalize(listed_decisions.get("structuredContent", {}), root)
            if isinstance(structured, dict) and isinstance(structured.get("decisions"), list):
                structured = {
                    **structured,
                    "decisions": sorted(structured["decisions"], key=lambda item: item.get("id") or ""),
                }
            return {"structured": structured, "text": normalize(tool_text(listed_decisions), root)}

        # CLI promotion (decision-1 from alpha) and the recovered pending
        # promotion (decision-9 from alpha/decision-7) already happened
        # before the MCP scenarios: the list must carry their provenance.
        obs["ws_decision_list_after_cli"] = decision_list_snapshot()
        view = client.call_tool("workspace_decision_view", {"id": "decision-1"})
        obs["ws_decision_view_promoted"] = normalize(view.get("structuredContent", {}), root)

        own = client.call_tool("workspace_decision_create", {"title": "Own Choice"})
        obs["ws_decision_create_own"] = normalize(tool_text(own), root)
        beta_create = client.call_tool(
            "workspace_project_call",
            {"projectId": "beta", "tool": "decision_create", "arguments": {"title": "Mcp Move"}},
        )
        obs["beta_decision_create"] = normalize(tool_text(beta_create), root)
        beta_files = sorted((root / "b/backlog/decisions").glob("*.md"))
        beta_id = beta_files[-1].name.split(" - ")[0] if beta_files else None
        promoted_mcp = client.call_tool(
            "workspace_decision_promote", {"projectId": "beta", "id": beta_id or ""}
        )
        obs["ws_decision_promote_mcp"] = {
            "text": normalize(tool_text(promoted_mcp), root),
            "beta_id": beta_id,
            "source_gone": not any((root / "b/backlog/decisions").glob(f"{beta_id}*.md")) if beta_id else None,
        }
        obs["ws_decision_list_after_mcp"] = decision_list_snapshot()

        # Pipelined parallel calls to two projects over one connection.
        id_alpha = client.send_only(
            "workspace_project_call",
            {"projectId": "alpha", "tool": "task_create", "arguments": {"title": "Mcp Parallel Alpha"}},
        )
        id_beta = client.send_only(
            "workspace_project_call",
            {"projectId": "beta", "tool": "task_create", "arguments": {"title": "Mcp Parallel Beta"}},
        )
        res_alpha = client.await_id(id_alpha)
        res_beta = client.await_id(id_beta)
        obs["parallel_mcp"] = {
            "alpha": normalize(tool_text(res_alpha), root),
            "beta": normalize(tool_text(res_beta), root),
        }
        alpha_text = normalize(tool_text(res_alpha), root)
        beta_text = normalize(tool_text(res_beta), root)
        obs["parallel_mcp_landed"] = {
            "alpha_has_own": "Mcp Parallel Alpha" in alpha_text,
            "beta_has_own": "Mcp Parallel Beta" in beta_text,
        }
        for key, folder, marker in (("alpha", "a", "Mcp Parallel Alpha"), ("beta", "b", "Mcp Parallel Beta")):
            hits = []
            for path in (root / folder / "backlog/tasks").glob("*.md"):
                if marker in path.read_text(encoding="utf-8"):
                    hits.append(path.name)
            obs[f"parallel_file_{key}"] = sorted(hits)
    finally:
        client.close()
    return obs


def subset_overview_records(body: Any) -> Any:
    if not isinstance(body, dict):
        return body
    tasks = [
        {
            "id": task.get("id"),
            "title": task.get("title"),
            "status": task.get("status"),
            "isReady": task.get("isReady"),
            "isBlocked": task.get("isBlocked"),
        }
        for task in body.get("tasks", [])
    ]
    return {
        "openTasks": body.get("openTasks"),
        "statusCounts": body.get("statusCounts"),
        "branch": body.get("branch"),
        "projectName": (body.get("config") or {}).get("projectName"),
        "tasks": tasks,
        "decisions": sorted(d.get("id") for d in body.get("decisions", [])),
        "drafts": sorted(d.get("id") for d in body.get("drafts", [])),
    }


def run_http_scenarios(binary: Path, root: Path, oracle: bool) -> tuple[dict[str, Any], int, ServerHandle]:
    port = free_port()
    server = ServerHandle(binary, root, port, oracle)
    obs: dict[str, Any] = {}
    try:
        status, body = http_json(server.base, "GET", "/api/workspace")
        obs["workspace_listing"] = {"status": status, "parsed": normalize(body, root)}
        status, body = http_json(server.base, "GET", "/projects/alpha/api/overview?draftCount=true")
        obs["overview_counts"] = {"status": status, "body": normalize(body, root)}
        status, body = http_json(server.base, "GET", "/projects/alpha/api/overview?records=true")
        obs["overview_records"] = {"status": status, "subset": subset_overview_records(body)}
        status, body = http_json(server.base, "GET", "/workspace/api/record-index")
        obs["record_index"] = {
            "status": status,
            "docs": sorted(
                ({"id": d.get("id"), "title": d.get("title"), "type": d.get("type"), "path": d.get("path")} for d in body.get("docs", [])),
                key=lambda item: item["id"] or "",
            ),
            "decisions": sorted(
                (
                    {
                        "id": d.get("id"),
                        "title": d.get("title"),
                        "sourceProject": d.get("sourceProject"),
                        "sourceDecisionId": d.get("sourceDecisionId"),
                        "status": d.get("status"),
                    }
                    for d in body.get("decisions", [])
                ),
                key=lambda item: item["id"] or "",
            ),
            "statuses": body.get("statuses"),
        }
        status, body = http_json(server.base, "POST", "/projects/beta/api/decisions", {"title": "Http Move"})
        obs["http_decision_create"] = {"status": status, "id": (body or {}).get("id") if isinstance(body, dict) else None}
        decision_id = (body or {}).get("id") if isinstance(body, dict) else None
        if decision_id:
            mstatus, mbody = http_json(
                server.base, "POST", f"/projects/beta/api/decisions/{decision_id}/move-to-workspace", {}
            )
            obs["http_move"] = {
                "status": mstatus,
                "subset": {
                    "id": (mbody or {}).get("id"),
                    "title": (mbody or {}).get("title"),
                    "sourceProject": (mbody or {}).get("sourceProject"),
                    "sourceDecisionId": (mbody or {}).get("sourceDecisionId"),
                }
                if isinstance(mbody, dict)
                else mbody,
            }
            obs["http_move_source_gone"] = not any(
                (root / "b/backlog/decisions").glob(f"{decision_id}*.md")
            )
        status, body = http_json(server.base, "POST", "/workspace/api/docs", {"title": "Http Doc", "content": "Body"})
        obs["http_doc_create"] = {
            "status": status,
            "subset": {"id": (body or {}).get("id"), "title": (body or {}).get("title")} if isinstance(body, dict) else body,
        }
        status, body = http_json(server.base, "GET", "/api/tasks")
        obs["bare_api"] = {"status": status, "body": body}
        status, body = http_json(server.base, "GET", "/projects/nope/api/tasks")
        obs["unknown_project"] = {"status": status, "body": normalize(body, root)}
        status, body = http_json(server.base, "GET", "/projects/gone/api/overview")
        obs["gone_project"] = {"status": status, "body": normalize(body, root)}
        for key, folder, query in (("alpha", "alpha", "Review"), ("beta", "beta", "Ship")):
            status, body = http_json(server.base, "GET", f"/projects/{folder}/api/search?query={query}")
            results = body if isinstance(body, list) else (body or {}).get("results", [])
            obs[f"search_{key}"] = {
                "status": status,
                "hits": sorted(
                    ({"id": r.get("id"), "title": r.get("title")} for r in results if isinstance(r, dict)),
                    key=lambda item: item["id"] or "",
                ),
            }
        with urllib.request.urlopen(server.base + "/", timeout=10) as response:
            html = response.read().decode("utf-8")
            obs["shell"] = {
                "status": response.status,
                "content_type": response.headers.get_content_type(),
                "has_chunk_script": "chunk-" in html,
            }
            match = re.search(r"(chunk-[a-z0-9]+\.js)", html)
            obs["js_asset"] = match.group(1) if match else None
        if obs["js_asset"]:
            with urllib.request.urlopen(server.base + "/" + obs["js_asset"], timeout=30) as response:
                payload = response.read()
                obs["js_asset_sha256"] = hashlib.sha256(payload).hexdigest()
                obs["js_asset_bytes"] = len(payload)
        obs["sse"] = run_sse_scenario(binary, root, server)
    except Exception:
        server.stop()
        raise
    return obs, port, server


def run_sse_scenario(binary: Path, root: Path, server: ServerHandle) -> dict[str, Any]:
    obs: dict[str, Any] = {}
    consumer = SseConsumer(server.port)
    try:
        obs["headers_event_stream"] = "text/event-stream" in consumer.headers.lower()
        obs["headers_no_cache"] = "no-cache" in consumer.headers.lower()
        obs["first_connected"] = consumer.wait_for(": connected", timeout=5)
        run_cli(binary, root, ["workspace", "doc", "create", "Sse One"])
        obs["changed_after_create"] = consumer.wait_for("data: changed", timeout=10)
    finally:
        consumer.close()
    time.sleep(0.3)
    consumer2 = SseConsumer(server.port)
    try:
        obs["reconnect_connected"] = consumer2.wait_for(": connected", timeout=5)
        quiet = consumer2.collect_quiet(0.9)
        obs["no_replay_after_reconnect"] = not any("data:" in event for event in quiet)
        run_cli(binary, root, ["workspace", "doc", "create", "Sse Two"])
        obs["changed_after_reconnect"] = consumer2.wait_for("data: changed", timeout=10)
    finally:
        consumer2.close()
    time.sleep(0.3)
    run_cli(binary, root, ["workspace", "doc", "create", "Sse Three"])
    consumer3 = SseConsumer(server.port)
    try:
        obs["connected_after_cancel"] = consumer3.wait_for(": connected", timeout=5)
        run_cli(binary, root, ["workspace", "doc", "create", "Sse Four"])
        obs["changed_after_cancel"] = consumer3.wait_for("data: changed", timeout=10)
        server.stop()
        deadline = time.time() + 8
        while time.time() < deadline and not consumer3.eof:
            consumer3.collect_quiet(0.3)
        obs["closed_on_shutdown"] = consumer3.eof
    finally:
        consumer3.close()
    return obs


def run_browser_journey(binary: Path, root: Path, evidence_dir: Path) -> dict[str, Any]:
    """Candidate-only visual journey: CLI/MCP writes are visible in Web."""
    from playwright.sync_api import sync_playwright

    port = free_port()
    server = ServerHandle(binary, root, port, oracle=False)
    obs: dict[str, Any] = {"port": port}
    try:
        executables = sorted(
            (Path.home() / ".cache/ms-playwright").glob("chromium-*/chrome-linux64/chrome")
        )
        launch_options: dict[str, Any] = {"args": ["--no-sandbox"]}
        if executables:
            launch_options["executable_path"] = str(executables[-1])
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(**launch_options)
            page = browser.new_page(viewport={"width": 1400, "height": 900})
            page.goto(server.base + "/", wait_until="networkidle", timeout=30000)
            page.wait_for_timeout(2500)
            overview_text = page.inner_text("body")
            obs["overview_shows_alpha"] = "Alpha" in overview_text
            obs["overview_shows_beta_name"] = "Bee" in overview_text
            obs["overview_shows_gone_error"] = "gone" in overview_text or "ENOENT" in overview_text
            evidence_dir.mkdir(parents=True, exist_ok=True)
            page.screenshot(path=str(evidence_dir / "candidate-overview.png"), full_page=True)
            page.keyboard.press("Control+k")
            page.wait_for_timeout(800)
            page.keyboard.type("Review page")
            page.wait_for_timeout(2500)
            search_text = page.inner_text("body")
            obs["search_finds_review_page"] = "Review page" in search_text
            obs["search_names_alpha"] = "Alpha" in search_text
            obs["search_declares_not_searched"] = (
                "NOT SEARCHED" in search_text and "gone" in search_text and "ENOENT" in search_text
            )
            page.screenshot(path=str(evidence_dir / "candidate-search.png"), full_page=True)
            result = page.get_by_text("Review page", exact=False).first
            if obs["search_finds_review_page"]:
                try:
                    page.keyboard.press("Enter")
                    page.wait_for_timeout(3000)
                    if "/projects/alpha/" not in page.url:
                        result.click(force=True)
                        page.wait_for_timeout(3000)
                    obs["opened_project_url"] = page.url
                    obs["opened_alpha_tasks"] = "/projects/alpha/" in page.url
                except Exception as error:  # keep the rest of the journey recorded
                    obs["open_error"] = f"{type(error).__name__}: {error}"
                    obs["opened_alpha_tasks"] = False
            browser.close()
    finally:
        server.stop()
    return obs


LIMITATIONS = [
    "workspace browse (TUI de records del workspace) pertenece a la superficie TUI de HDB-26 y no se ejecuta aqui: NOT_RUN.",
    "El recorrido visual usa Chromium headless de Playwright contra el candidato; el oráculo no se recorre visualmente porque sirve el mismo bundle (bytes comparados en el escenario HTTP).",
    "La búsqueda workspace agrupa en el cliente: la evidencia visual acredita el diálogo sobre el candidato y las respuestas por proyecto se comparan contra el oráculo por HTTP; no se afirma cobertura de ramas (el recorrido por proyecto es la copia de trabajo local).",
    "Los proyectos no observados (gone/empty) se marcan con su error del manifiesto; no se presume acceso ni paridad en recursos privados desconocidos.",
    "La igualdad de archivos promovidos se compara semánticamente (frontmatter parseado y cuerpo), no por orden de claves del frontmatter.",
]


def git_status() -> str:
    result = subprocess.run(
        ["git", "status", "--porcelain"],
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
        timeout=30,
    )
    return result.stdout


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--oracle-bin", required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    parser.add_argument("--keep-fixtures", action="store_true")
    args = parser.parse_args()

    candidate = Path(args.candidate_bin).resolve()
    oracle = Path(args.oracle_bin).resolve()
    output = Path(args.output)
    evidence_dir = output.parent
    base_tmp = Path(tempfile.mkdtemp(prefix="hdb23-evidence-"))
    roots = {"oracle": make_workspace(base_tmp / "oracle"), "candidate": make_workspace(base_tmp / "candidate")}
    observations: dict[str, dict[str, Any]] = {}
    try:
        for side, binary in (("oracle", oracle), ("candidate", candidate)):
            root = roots[side]
            observations[side] = {}
            observations[side]["cli"] = run_cli_scenarios(binary, root)
            observations[side]["pending"] = run_pending_recovery(binary, root)
            observations[side]["mcp"] = run_mcp_scenarios(binary, root)
            http_obs, _, _ = run_http_scenarios(binary, root, oracle=(side == "oracle"))
            observations[side]["http"] = http_obs
        try:
            browser_obs = run_browser_journey(candidate, roots["candidate"], evidence_dir)
        except Exception as error:  # recorded as FAIL below, never hidden
            browser_obs = {"error": f"{type(error).__name__}: {error}"}
    finally:
        if not args.keep_fixtures:
            shutil.rmtree(base_tmp, ignore_errors=True)

    o, c = observations["oracle"], observations["candidate"]
    compare("1", "workspace list --json conserva keys/rutas/nombres/orden y cuentas", o["cli"]["list_json"], c["cli"]["list_json"])
    compare("1", "workspace list --plain coincide", o["cli"]["list_plain"], c["cli"]["list_plain"])
    compare("1", "alias a los mismos datos detectado en ambos", o["cli"]["alias"], c["cli"]["alias"])
    for name, label in [
        ("dup", "claves duplicadas rechazadas"),
        ("badkey", "clave de proyecto invalida rechazada"),
        ("nopath", "proyecto sin path rechazado"),
        ("baddir", "backlog_directory no relativo rechazado"),
    ]:
        compare("1", label, o["cli"][name], c["cli"][name])
    compare("1", "solape records/proyecto rechazado", o["cli"]["overlap"], c["cli"]["overlap"])
    compare("2", "sin seleccion se exige proyecto explicito", o["cli"]["no_selection"], c["cli"]["no_selection"])
    compare("2", "clave desconocida", o["cli"]["unknown_key"], c["cli"]["unknown_key"])
    compare("2", "clave con proyecto no disponible", o["cli"]["gone_key"], c["cli"]["gone_key"])
    compare("2", "escrituras CLI paralelas por proyecto", o["cli"]["parallel_cli"], c["cli"]["parallel_cli"])
    compare("2", "tareas de alpha tras seleccion", o["cli"]["tasks_alpha"], c["cli"]["tasks_alpha"])
    compare("2", "tareas de beta tras seleccion", o["cli"]["tasks_beta"], c["cli"]["tasks_beta"])
    compare("2", "llamadas MCP paralelas pipelined por proyecto (sin estado global)", o["mcp"]["parallel_mcp"], c["mcp"]["parallel_mcp"])
    compare("2", "archivos MCP paralelos caen en su proyecto", (o["mcp"]["parallel_file_alpha"], o["mcp"]["parallel_file_beta"]), (c["mcp"]["parallel_file_alpha"], c["mcp"]["parallel_file_beta"]))
    compare("3", "workspace doc create/list en su autoridad", (o["cli"]["ws_doc_create"], o["cli"]["ws_doc_list"]), (c["cli"]["ws_doc_create"], c["cli"]["ws_doc_list"]))
    compare("3", "promocion CLI de decision con procedencia", (o["cli"]["promote"], o["cli"]["promoted_file"], o["cli"]["promote_source_gone"]), (c["cli"]["promote"], c["cli"]["promoted_file"], c["cli"]["promote_source_gone"]))
    compare("3", "re-promocion sin duplicar", o["cli"]["promote_again"], c["cli"]["promote_again"])
    compare("3", "recuperacion de promocion pendiente", o["pending"], c["pending"])
    compare("4", "MCP initialize/capabilities", o["mcp"]["initialize"], c["mcp"]["initialize"])
    compare("4", "MCP tools/list workspace (nombres, esquemas, anotaciones)", o["mcp"]["tools_list"], c["mcp"]["tools_list"])
    compare("4", "MCP resources/list workspace", o["mcp"]["resources_list"], c["mcp"]["resources_list"])
    compare("4", "MCP resource overview workspace", o["mcp"]["resource_overview"], c["mcp"]["resource_overview"])
    compare("4", "MCP get_backlog_instructions workspace", o["mcp"]["instructions_text"], c["mcp"]["instructions_text"])
    compare("4", "workspace_list_projects", (o["mcp"]["list_projects"], o["mcp"]["list_projects_text_parsed"]), (c["mcp"]["list_projects"], c["mcp"]["list_projects_text_parsed"]))
    compare("4", "workspace_project_tools nombres y esquema task_create", (o["mcp"]["project_tools_names"], o["mcp"]["project_tools_task_create_schema"]), (c["mcp"]["project_tools_names"], c["mcp"]["project_tools_task_create_schema"]))
    compare("4", "workspace_project_call task_list", o["mcp"]["project_call_task_list"], c["mcp"]["project_call_task_list"])
    compare("4", "workspace_project_call a proyecto no disponible", o["mcp"]["project_call_gone"], c["mcp"]["project_call_gone"])
    compare("4", "tools de records workspace por MCP", (o["mcp"]["ws_document_create"], o["mcp"]["ws_document_list"]), (c["mcp"]["ws_document_create"], c["mcp"]["ws_document_list"]))
    compare("3", "workspace_decision_list MCP tras promocion CLI y recuperacion de pendiente (procedencia)", o["mcp"]["ws_decision_list_after_cli"], c["mcp"]["ws_decision_list_after_cli"])
    compare("3", "workspace_decision_view MCP de la promovida (procedencia)", o["mcp"]["ws_decision_view_promoted"], c["mcp"]["ws_decision_view_promoted"])
    compare("3", "workspace_decision_list MCP tras promocion por MCP y decision propia (procedencia y ausencia limpia)", (o["mcp"]["ws_decision_promote_mcp"]["beta_id"], o["mcp"]["ws_decision_promote_mcp"]["source_gone"], o["mcp"]["ws_decision_list_after_mcp"]), (c["mcp"]["ws_decision_promote_mcp"]["beta_id"], c["mcp"]["ws_decision_promote_mcp"]["source_gone"], c["mcp"]["ws_decision_list_after_mcp"]))
    compare("4", "GET /api/workspace", o["http"]["workspace_listing"], c["http"]["workspace_listing"])
    compare("4", "overview counts por proyecto", o["http"]["overview_counts"], c["http"]["overview_counts"])
    compare("4", "overview records por proyecto", o["http"]["overview_records"], c["http"]["overview_records"])
    compare("4", "record-index workspace", o["http"]["record_index"], c["http"]["record_index"])
    compare("4", "move-to-workspace por HTTP", (o["http"]["http_move"], o["http"]["http_move_source_gone"]), (c["http"]["http_move"], c["http"]["http_move_source_gone"]))
    compare("4", "create doc workspace por HTTP", o["http"]["http_doc_create"], c["http"]["http_doc_create"])
    compare("4", "errores de direccion sin proyecto y proyecto desconocido/caido", (o["http"]["bare_api"], o["http"]["unknown_project"], o["http"]["gone_project"]), (c["http"]["bare_api"], c["http"]["unknown_project"], c["http"]["gone_project"]))
    compare("4", "shell SPA y bundle JS servido identico", (o["http"]["shell"], o["http"]["js_asset_sha256"], o["http"]["js_asset_bytes"]), (c["http"]["shell"], c["http"]["js_asset_sha256"], c["http"]["js_asset_bytes"]))
    compare("5", "busqueda por proyecto (entradas del agrupado Web)", (o["http"]["search_alpha"], o["http"]["search_beta"]), (c["http"]["search_alpha"], c["http"]["search_beta"]))
    compare("7", "SSE records: conexion/cambio/reconexion/sin replay/cancelacion/cierre", o["http"]["sse"], c["http"]["sse"])

    visual_ok = all(
        browser_obs.get(key)
        for key in ("overview_shows_alpha", "overview_shows_beta_name", "search_finds_review_page", "opened_alpha_tasks")
    )
    record(
        "6",
        "recorrido Web candidato: overview con alpha/beta, busqueda agrupa y abre el proyecto",
        "PASS" if visual_ok else "FAIL",
        browser_obs,
    )
    record(
        "6",
        "proyecto inaccesible visible como no observado (error en listing, sin acceso presumido)",
        "PASS" if browser_obs.get("overview_shows_gone_error") else "FAIL",
        {"overview_shows_gone_error": browser_obs.get("overview_shows_gone_error")},
    )
    record(
        "5",
        "busqueda Web declara proyectos no consultados (NOT SEARCHED con motivo)",
        "PASS" if browser_obs.get("search_declares_not_searched") else "FAIL",
        {"search_declares_not_searched": browser_obs.get("search_declares_not_searched")},
    )
    record("4", "workspace browse TUI", "NOT_RUN", "superficie TUI de HDB-26; ver limitaciones")

    version = run_cli(candidate, REPO_ROOT, ["--version"])
    outcome = "PASS" if all(case["status"] in ("PASS", "NOT_RUN") for case in CASES) and any(
        case["status"] == "PASS" for case in CASES
    ) else "FAIL"
    receipt = {
        "schema": "hodei-boards/hdb23-receipt@1",
        "task": "HDB-23",
        "surface": "PAR-17",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": {"head": args.head, "git_status_porcelain_before_write": git_status()},
        "candidate": {
            "binary": str(candidate),
            "version": version.stdout.strip(),
            "sha256": sha256_file(candidate),
        },
        "oracle": {"binary": str(oracle), "sha256": sha256_file(oracle)},
        "cases": CASES,
        "browser_journey": browser_obs,
        "limitations": LIMITATIONS,
        "outcome": outcome,
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    counts = {"PASS": 0, "FAIL": 0, "NOT_RUN": 0}
    for case in CASES:
        counts[case["status"]] = counts.get(case["status"], 0) + 1
    print(json.dumps({"outcome": outcome, "counts": counts, "receipt": str(output)}))
    return 0 if outcome == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())



