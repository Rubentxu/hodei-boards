#!/usr/bin/env python3
"""Regenerate the pinned Backlog.md surface inventory.

This is a laboratory tool: it reads the fixed snapshot checkout and the
intake seed CSV (both read-only) and writes the versioned JSON artifacts under
compat/parity/. Offline validation consumes those JSON files and never runs
this script or touches the network.
"""

from __future__ import annotations

import argparse
import copy
import csv
import hashlib
import json
import os
import re
import shutil
import subprocess
from pathlib import Path
from typing import Any

COMMIT = "236629be15381f6c3694026854d6e53441b2280c"
SOURCE_DIGEST = "90aded65de7f48a820a8e004b7331cadf5101721ab661dc3890d3810527e054c"

PAR_TO_HDB = {
    "PAR-02": "HDB-3",
    "PAR-03": "HDB-5",
    "PAR-04": "HDB-6",
    "PAR-10": "HDB-7",
    "PAR-05": "HDB-9",
    "PAR-11": "HDB-10",
    "PAR-06": "HDB-11",
    "PAR-07": "HDB-12",
    "PAR-08": "HDB-13",
    "PAR-19": "HDB-14",
    "PAR-09": "HDB-15",
    "PAR-13": "HDB-16",
    "PAR-12": "HDB-17",
    "PAR-15": "HDB-18",
    "PAR-14": "HDB-20",
    "PAR-17": "HDB-23",
    "PAR-21": "HDB-24",
    "PAR-18": "HDB-25",
    "PAR-16": "HDB-26",
    "PAR-20": "HDB-28",
    "PAR-01": "HDB-2",
}

CLI_OWNERS = {
    "init": ("PAR-02", ["PAR-07", "PAR-19"]),
    "task": ("PAR-03", ["PAR-04", "PAR-05", "PAR-06", "PAR-09", "PAR-11"]),
    "search": ("PAR-09", []),
    "draft": ("PAR-05", ["PAR-03"]),
    "milestone": ("PAR-06", ["PAR-03"]),
    "board": ("PAR-15", ["PAR-14", "PAR-18"]),
    "doc": ("PAR-10", ["PAR-14", "PAR-17"]),
    "decision": ("PAR-11", ["PAR-14", "PAR-17"]),
    "agents": ("PAR-12", ["PAR-02"]),
    "config": ("PAR-02", ["PAR-19"]),
    "doctor": ("PAR-19", ["PAR-02"]),
    "cleanup": ("PAR-19", ["PAR-05"]),
    "browser": ("PAR-14", ["PAR-13", "PAR-18"]),
    "overview": ("PAR-02", ["PAR-14", "PAR-09"]),
    "workspace": ("PAR-17", ["PAR-10", "PAR-11", "PAR-16"]),
    "completion": ("PAR-20", ["PAR-02"]),
    "instructions": ("PAR-12", []),
    "mcp": ("PAR-12", ["PAR-17"]),
}

TASK_SUB_OWNERS = {
    "create": ("PAR-03", ["PAR-04", "PAR-05"]),
    "list": ("PAR-09", ["PAR-03", "PAR-08"]),
    "edit": ("PAR-03", ["PAR-04", "PAR-06", "PAR-11"]),
    "ask": ("PAR-11", ["PAR-03"]),
    "answer": ("PAR-11", ["PAR-03"]),
    "view": ("PAR-03", ["PAR-09", "PAR-11"]),
    "promote-answer": ("PAR-11", ["PAR-03"]),
    "archive": ("PAR-05", ["PAR-03", "PAR-07"]),
    "delete": ("PAR-05", ["PAR-03", "PAR-07"]),
    "restore": ("PAR-05", ["PAR-03", "PAR-07"]),
    "demote": ("PAR-05", ["PAR-03"]),
    "complete": ("PAR-05", ["PAR-03"]),
}

CLI_COMPS = {
    "init": ["COMP-001", "COMP-002", "COMP-006", "COMP-007", "COMP-008"],
    "task": ["COMP-009", "COMP-010", "COMP-012", "COMP-014", "COMP-015", "COMP-016", "COMP-017", "COMP-018", "COMP-025"],
    "search": ["COMP-029", "COMP-030", "COMP-031"],
    "draft": ["COMP-019"],
    "milestone": ["COMP-026"],
    "board": ["COMP-025", "COMP-037", "COMP-045"],
    "doc": ["COMP-027", "COMP-028"],
    "decision": ["COMP-027", "COMP-028"],
    "agents": ["COMP-041", "COMP-042"],
    "config": ["COMP-007", "COMP-008"],
    "doctor": ["COMP-045"],
    "cleanup": ["COMP-045"],
    "browser": ["COMP-038", "COMP-040", "COMP-045"],
    "overview": ["COMP-031"],
    "workspace": ["COMP-043", "COMP-028", "COMP-042"],
    "completion": ["COMP-033"],
    "instructions": ["COMP-041", "COMP-042"],
    "mcp": ["COMP-041", "COMP-042"],
}


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def help_text(oracle: str, path: list[str]) -> str:
    env = dict(os.environ)
    env["NO_COLOR"] = "1"
    command = [oracle, *path, "--help"] if path else [oracle, "--help"]
    process = subprocess.run(command, capture_output=True, text=True, env=env, check=False)
    return process.stdout + process.stderr


def parse_help(text: str) -> dict[str, Any]:
    lines = text.splitlines()
    commands: list[dict[str, Any]] = []
    options: list[dict[str, Any]] = []
    usage = next((line.strip() for line in lines if line.startswith("Usage:")), "")
    section = None
    current_option: dict[str, Any] | None = None
    for line in lines:
        stripped = line.strip()
        if line.startswith("Commands:"):
            section = "commands"
            current_option = None
            continue
        if line.startswith("Options:"):
            section = "options"
            current_option = None
            continue
        if line.startswith("Arguments:") or not line.startswith(" "):
            section = None
            current_option = None
            continue
        if not stripped:
            continue
        if section == "commands":
            match = re.match(r"^  (\S+(?:\|\S+)*)\s*(.*)$", line)
            if match:
                names = match.group(1).split("|")
                commands.append(
                    {"name": names[0], "aliases": names[1:], "description": match.group(2).strip()}
                )
        elif section == "options":
            if stripped.startswith("-"):
                parts = re.split(r"\s{2,}", stripped, maxsplit=1)
                spec = parts[0].strip()
                description = parts[1].strip() if len(parts) > 1 else ""
                flags = re.findall(r"(?<![A-Za-z0-9-])(--?[A-Za-z0-9][\w-]*)", spec)
                current_option = {"spec": spec, "flags": flags, "description": description}
                options.append(current_option)
            elif current_option is not None:
                current_option["description"] = (
                    current_option["description"] + " " + stripped
                ).strip()
    return {"usage": usage, "commands": commands, "options": options}


def cli_owner(path: list[str]) -> tuple[str, list[str]]:
    top = path[0]
    if top == "task" and len(path) >= 2:
        if path[1] in TASK_SUB_OWNERS:
            return TASK_SUB_OWNERS[path[1]]
    if top == "board" and len(path) >= 2 and path[1] == "export":
        return "PAR-18", ["PAR-14", "PAR-19"]
    if top == "browser" and len(path) >= 2 and path[1] == "export":
        return "PAR-18", ["PAR-14"]
    return CLI_OWNERS[top]


def extract_cli(oracle_bin: str) -> tuple[list[dict[str, Any]], int, int]:
    nodes: list[dict[str, Any]] = []

    def visit(path: list[str], aliases: list[str], description: str, hidden: bool = False) -> None:
        parsed = parse_help(help_text(oracle_bin, path))
        owner, related = cli_owner(path)
        node_id = "CLI-" + "-".join(path)
        nodes.append(
            {
                "id": node_id,
                "kind": "cli-command",
                "path": path,
                "aliases": aliases,
                "description": description,
                "usage": parsed["usage"],
                "options": parsed["options"],
                "owner": owner,
                "related_owners": related,
                "linked_behaviors": CLI_COMPS.get(path[0], []),
                "hidden": hidden,
                "status": "SOURCE_OBSERVED" if hidden else "RUNTIME_OBSERVED",
                "provenance": (
                    "snapshot src/cli.ts:4181 (hidden command)"
                    if hidden
                    else "compiled oracle --help: backlog " + " ".join(path) + " --help"
                ),
            }
        )
        if hidden:
            return
        for sub in parsed["commands"]:
            if sub["name"] == "help":
                continue
            visit(path + [sub["name"]], sub["aliases"], sub["description"])

    root = parse_help(help_text(oracle_bin, []))
    for command in root["commands"]:
        if command["name"] == "help":
            continue
        visit([command["name"]], command["aliases"], command["description"])
    nodes.append(
        {
            "id": "CLI-GLOBAL-OPTIONS",
            "kind": "cli-global-options",
            "path": [],
            "options": root["options"],
            "owner": "PAR-02",
            "related_owners": ["PAR-12", "PAR-20"],
            "linked_behaviors": [],
            "status": "RUNTIME_OBSERVED",
            "provenance": "compiled oracle --help root options",
        }
    )
    nodes.append(
        {
            "id": "CLI-TASK-COMPLETE-HIDDEN",
            "kind": "cli-command",
            "path": ["task", "complete"],
            "aliases": [],
            "description": "hidden compatibility command parsed as task complete [ignored...]",
            "usage": "backlog task complete [ignored...]",
            "options": [],
            "owner": "PAR-05",
            "related_owners": ["PAR-03"],
            "linked_behaviors": ["COMP-019", "COMP-020", "COMP-021"],
            "hidden": True,
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/cli.ts:4181",
        }
    )
    option_count = sum(len(node["options"]) for node in nodes)
    return nodes, len(nodes), option_count


def endpoint(
    method: str,
    path: str,
    owner: str,
    related: list[str],
    comps: list[str],
    source: str,
    status: str = "SOURCE_OBSERVED",
) -> dict[str, Any]:
    return {
        "id": "HTTP-" + method + "-" + path.replace("/", "-").replace(":", "").replace("*", "wildcard").replace(" ", "_").replace("?", "").replace("(", "").replace(")", "").replace(";", "").replace("=", "-"),
        "method": method,
        "path": path,
        "owner": owner,
        "related_owners": related,
        "linked_behaviors": comps,
        "status": status,
        "provenance": "snapshot " + source,
    }


def http_endpoints() -> list[dict[str, Any]]:
    record = "src/server/record-routes.ts:350-405"
    project = "src/server/project.ts:325-416"
    index = "src/server/index.ts:175-250,423-447"
    entries: list[dict[str, Any]] = []
    for method, path in [
        ("GET", "/"),
        ("GET", "/api/workspace"),
        ("GET", "/api/version"),
        ("GET", "/workspace/api/record-events"),
        ("GET", "/workspace/api/record-index"),
        ("GET", "/api/asset"),
        ("POST", "/api/open"),
        ("GET", "/api/overview"),
        ("POST", "/api/decisions/:id/move-to-workspace"),
    ]:
        if path == "/api/asset":
            entries.append(endpoint(method, "/assets/*", "PAR-14", ["PAR-13"], ["COMP-038"], index))
        elif path in {"/", "/api/workspace", "/api/version"}:
            owners = {
                "/": ("PAR-14", ["PAR-13"]),
                "/api/workspace": ("PAR-17", ["PAR-13", "PAR-14"]),
                "/api/version": ("PAR-13", ["PAR-14"]),
            }
            owner, related = owners[path]
            entries.append(endpoint(method, path, owner, related, ["COMP-038", "COMP-039"], index))
        elif path == "/workspace/api/record-events":
            entries.append(endpoint(method, path, "PAR-17", ["PAR-13"], ["COMP-039", "COMP-043"], index))
        elif path == "/workspace/api/record-index":
            entries.append(endpoint(method, path, "PAR-17", ["PAR-13"], ["COMP-043", "COMP-027"], index))
        elif path in {"/api/open", "/api/overview", "/api/decisions/:id/move-to-workspace"}:
            entries.append(
                endpoint(method, "/projects/:id" + path, "PAR-17", ["PAR-13", "PAR-14"], ["COMP-043", "COMP-039"], index)
            )
    entries.append(
        endpoint(
            "GET",
            "/projects/:id/ws?view=overview (WebSocket upgrade)",
            "PAR-13",
            ["PAR-17", "PAR-14"],
            ["COMP-039", "COMP-043"],
            index,
        )
    )
    entries.append(
        endpoint(
            "GET",
            "/ws (WebSocket upgrade; /projects/:id/ws in workspace)",
            "PAR-13",
            ["PAR-14", "PAR-17"],
            ["COMP-039"],
            index,
        )
    )
    workspace_record_routes = [
        ("GET", "/api/decision-statuses"),
        ("GET", "/api/docs"),
        ("POST", "/api/docs"),
        ("GET", "/api/doc/:id"),
        ("GET", "/api/document-files"),
        ("PUT", "/api/document-files"),
        ("POST", "/api/document-files/open-in-editor"),
        ("GET", "/api/docs/:id"),
        ("PUT", "/api/docs/:id"),
        ("POST", "/api/docs/:id/archive"),
        ("POST", "/api/docs/:id/open-in-editor"),
        ("GET", "/api/decisions"),
        ("POST", "/api/decisions"),
        ("GET", "/api/decision/:id"),
        ("GET", "/api/decisions/:id"),
        ("PUT", "/api/decisions/:id"),
        ("POST", "/api/decisions/:id/archive"),
        ("POST", "/api/decisions/:id/open-in-editor"),
    ]
    for method, path in workspace_record_routes:
        entries.append(endpoint(method, "/workspace" + path, "PAR-17", ["PAR-10", "PAR-11", "PAR-13"], ["COMP-043", "COMP-027"], record))
        entries.append(endpoint(method, path, "PAR-13", ["PAR-10", "PAR-11", "PAR-14"], ["COMP-027", "COMP-028"], record))
    project_routes = [
        ("GET", "/api/tasks"),
        ("POST", "/api/tasks"),
        ("GET", "/api/task/:id"),
        ("GET", "/api/tasks/:id"),
        ("PUT", "/api/tasks/:id"),
        ("POST", "/api/tasks/:id/promote-answer"),
        ("POST", "/api/tasks/:id/archive"),
        ("POST", "/api/tasks/:id/demote"),
        ("GET", "/api/statuses"),
        ("GET", "/api/config"),
        ("PUT", "/api/config"),
        ("GET", "/api/drafts"),
        ("POST", "/api/drafts/:id/promote"),
        ("GET", "/api/milestones"),
        ("POST", "/api/milestones"),
        ("GET", "/api/milestones/archived"),
        ("GET", "/api/milestones/:id"),
        ("PUT", "/api/milestones/:id"),
        ("DELETE", "/api/milestones/:id"),
        ("POST", "/api/milestones/:id/archive"),
        ("POST", "/api/tasks/reorder"),
        ("POST", "/api/tasks/move"),
        ("GET", "/api/tasks/cleanup"),
        ("GET", "/api/tasks/duplicates"),
        ("POST", "/api/tasks/duplicates"),
        ("POST", "/api/tasks/cleanup/execute"),
        ("GET", "/api/statistics"),
        ("GET", "/api/status"),
        ("POST", "/api/init"),
        ("GET", "/api/search"),
        ("GET", "/api/project-file"),
        ("POST", "/api/project-file/open-in-editor"),
    ]
    maintenance = {
        "/api/tasks/cleanup",
        "/api/tasks/duplicates",
        "/api/tasks/cleanup/execute",
    }
    special_owner = {
        "/api/init": ("PAR-02", ["PAR-13", "PAR-21"], ["COMP-001"]),
        "/api/project-file/open-in-editor": ("PAR-14", ["PAR-13"], ["COMP-038"]),
    }
    for method, path in project_routes:
        if path in special_owner:
            owner, related, comps = special_owner[path]
        elif path in maintenance:
            owner, related, comps = "PAR-21", ["PAR-19", "PAR-14"], ["COMP-045"]
        elif path.startswith("/api/search"):
            owner, related, comps = "PAR-13", ["PAR-09", "PAR-14"], ["COMP-029", "COMP-030"]
        elif path.startswith("/api/milestones"):
            owner, related, comps = "PAR-13", ["PAR-06", "PAR-14"], ["COMP-026"]
        elif path.startswith("/api/drafts"):
            owner, related, comps = "PAR-13", ["PAR-05", "PAR-14"], ["COMP-019"]
        elif "promote-answer" in path:
            owner, related, comps = "PAR-13", ["PAR-11", "PAR-14"], ["COMP-044"]
        elif path.startswith("/api/tasks/reorder") or path.startswith("/api/tasks/move"):
            owner, related, comps = "PAR-13", ["PAR-06", "PAR-14"], ["COMP-025"]
        elif path.startswith("/api/tasks"):
            owner, related, comps = "PAR-13", ["PAR-03", "PAR-14"], ["COMP-014", "COMP-025"]
        else:
            owner, related, comps = "PAR-13", ["PAR-14"], ["COMP-038", "COMP-039"]
        entries.append(endpoint(method, path, owner, related, comps, project))
    for method, path in [
        ("GET", "/tasks"),
        ("GET", "/tasks/*"),
        ("GET", "/board"),
        ("GET", "/board/*"),
        ("GET", "/milestones"),
        ("GET", "/drafts"),
        ("GET", "/documentation"),
        ("GET", "/documentation/*"),
        ("GET", "/decisions"),
        ("GET", "/decisions/*"),
        ("GET", "/statistics"),
        ("GET", "/settings"),
    ]:
        owner = "PAR-14"
        related = ["PAR-13"]
        comps = ["COMP-038"]
        if "documentation" in path:
            related.append("PAR-10")
        if "decisions" in path:
            related.append("PAR-11")
        if "drafts" in path:
            related.append("PAR-05")
        if "milestones" in path:
            related.append("PAR-06")
        entries.append(endpoint(method, path, owner, related, comps, index + " (SPA page)"))
    return entries


def mcp_surfaces() -> dict[str, Any]:
    standalone_tools = [
        ("decision_create", ["PAR-11"]),
        ("decision_list", ["PAR-11"]),
        ("decision_update", ["PAR-11"]),
        ("decision_view", ["PAR-11"]),
        ("definition_of_done_defaults_get", ["PAR-04"]),
        ("definition_of_done_defaults_upsert", ["PAR-04"]),
        ("document_archive", ["PAR-10"]),
        ("document_create", ["PAR-10"]),
        ("document_delete", ["PAR-10"]),
        ("document_list", ["PAR-10"]),
        ("document_restore", ["PAR-10"]),
        ("document_search", ["PAR-10"]),
        ("document_update", ["PAR-10"]),
        ("document_view", ["PAR-10"]),
        ("get_backlog_instructions", ["PAR-12"]),
        ("milestone_add", ["PAR-06"]),
        ("milestone_archive", ["PAR-06"]),
        ("milestone_list", ["PAR-06"]),
        ("milestone_remove", ["PAR-06"]),
        ("milestone_rename", ["PAR-06"]),
        ("task_answer", ["PAR-11"]),
        ("task_archive", ["PAR-05"]),
        ("task_ask", ["PAR-11"]),
        ("task_create", ["PAR-03"]),
        ("task_delete", ["PAR-05"]),
        ("task_edit", ["PAR-03", "PAR-04"]),
        ("task_list", ["PAR-09"]),
        ("task_promote_answer", ["PAR-11"]),
        ("task_restore", ["PAR-05"]),
        ("task_search", ["PAR-09"]),
        ("task_view", ["PAR-03"]),
    ]
    tools = [
        {
            "id": "MCP-TOOL-" + name,
            "kind": "mcp-tool",
            "name": name,
            "scope": "project-standalone",
            "owner": "PAR-12",
            "related_owners": related,
            "linked_behaviors": ["COMP-041", "COMP-042"],
            "status": "RUNTIME_OBSERVED",
            "provenance": "compiled oracle mcp start stdio probe: initialize + tools/list",
        }
        for name, related in standalone_tools
    ]
    workspace_tools = [
        ("workspace_list_projects", "src/mcp/tools/workspace/index.ts:40"),
        ("workspace_project_tools", "src/mcp/tools/workspace/index.ts:75"),
        ("workspace_project_call", "src/mcp/tools/workspace/index.ts:97"),
        ("workspace_decision_promote", "src/mcp/tools/workspace/records.ts:28"),
        ("get_backlog_instructions", "src/mcp/tools/workspace/index.ts:30"),
        ("workspace_document_list", "src/mcp/tools/documents/index.ts:35"),
        ("workspace_document_view", "src/mcp/tools/documents/index.ts:46"),
        ("workspace_document_create", "src/mcp/tools/documents/index.ts:57"),
        ("workspace_document_update", "src/mcp/tools/documents/index.ts:69"),
        ("workspace_decision_list", "src/mcp/tools/decisions/index.ts:29-42"),
        ("workspace_decision_view", "src/mcp/tools/decisions/index.ts:29-42"),
        ("workspace_decision_create", "src/mcp/tools/decisions/index.ts:29-42"),
        ("workspace_decision_update", "src/mcp/tools/decisions/index.ts:29-42"),
    ]
    for name, source in workspace_tools:
        tools.append(
            {
                "id": "MCP-TOOL-WS-" + name,
                "kind": "mcp-tool",
                "name": name,
                "scope": "workspace",
                "owner": "PAR-12",
                "related_owners": ["PAR-17"],
                "linked_behaviors": ["COMP-041", "COMP-042", "COMP-043"],
                "status": "SOURCE_OBSERVED",
                "provenance": "snapshot " + source,
            }
        )
    resources = [
        {
            "id": "MCP-RESOURCE-" + uri.replace("://", "-").replace("/", "-"),
            "kind": "mcp-resource",
            "uri": uri,
            "name": name,
            "owner": "PAR-12",
            "related_owners": ["PAR-17"] if uri.endswith("overview") else [],
            "linked_behaviors": ["COMP-041", "COMP-042"],
            "status": "RUNTIME_OBSERVED",
            "provenance": "compiled oracle mcp start stdio probe: resources/list",
        }
        for uri, name in [
            ("backlog://workflow/overview", "Backlog Workflow Overview"),
            ("backlog://workflow/task-creation", "Task Creation Guide"),
            ("backlog://workflow/task-execution", "Task Execution Guide"),
            ("backlog://workflow/task-finalization", "Task Finalization Guide"),
        ]
    ]
    resources.append(
        {
            "id": "MCP-RESOURCE-init-required",
            "kind": "mcp-resource",
            "uri": "backlog://init-required",
            "name": "Backlog.md Not Initialized",
            "owner": "PAR-12",
            "related_owners": ["PAR-02"],
            "linked_behaviors": ["COMP-042", "COMP-002"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/mcp/resources/init-required/index.ts:8-36 (registered when project not initialized)",
        }
    )
    return {
        "runtime_observed": {
            "transport": "stdio",
            "server_info": "Backlog.md MCP server",
            "tools_count": len(standalone_tools),
            "resources_count": 4,
            "prompts_count": 0,
            "probe": "initialize + notifications/initialized + tools/list + resources/list + prompts/list against compiled oracle",
        },
        "tools": tools,
        "resources": resources,
        "prompts": [],
        "notes": [
            "ListPrompts/GetPrompt handlers exist in src/mcp/server.ts:329-330 but the runtime probe returned an empty prompt list.",
            "Workspace mode also registers unprefixed document_archive/restore/delete/search literals in src/mcp/tools/documents/index.ts:90-126; recorded as source observation, not inferred runtime behavior.",
            "MCP transport inferred from source/runtime is stdio only; no HTTP transport is claimed.",
        ],
    }


def event_surfaces() -> list[dict[str, Any]]:
    base = {
        "owner": "PAR-13",
        "related_owners": ["PAR-14", "PAR-17"],
        "linked_behaviors": ["COMP-039"],
        "status": "SOURCE_OBSERVED",
        "provenance": "snapshot src/server/project.ts:220-295, src/server/index.ts:331-334,423-447",
    }
    events = []
    for name, payload in [
        ("project-loading", "JSON {type:'loading', message}"),
        ("project-loaded", "JSON {type:'loaded'}"),
        ("project-error", "JSON {type:'error', message}"),
        ("tasks-updated", "string event, debounced 75 ms"),
        ("milestones-updated", "string event, widened scope"),
        ("config-updated", "string event"),
        ("ping-pong", "client message receives 'pong'"),
    ]:
        item = dict(base)
        item.update({"id": "WS-EVENT-" + name, "kind": "websocket-event", "event": name, "payload": payload})
        events.append(item)
    workspace_socket = dict(base)
    workspace_socket.update(
        {
            "id": "WS-EVENT-workspace-envelope",
            "kind": "websocket-event",
            "event": "projectId envelope",
            "payload": "JSON {projectId, event}; overview view uses view=overview query",
            "provenance": "snapshot src/server/project.ts:242-249, src/server/index.ts:439-447",
        }
    )
    events.append(workspace_socket)
    events.append(
        {
            "id": "SSE-workspace-record-events",
            "kind": "sse-event",
            "event": "connected comment and data: changed",
            "payload": ": connected then data: changed after 75 ms debounce; no cursor or replay",
            "owner": "PAR-17",
            "related_owners": ["PAR-13"],
            "linked_behaviors": ["COMP-039", "COMP-043"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/server/record-events.ts:1-50, src/server/index.ts:187-194",
        }
    )
    return events


def tui_surfaces() -> list[dict[str, Any]]:
    return [
        {
            "id": "TUI-board",
            "kind": "tui-screen",
            "name": "Task board (horizontal/vertical columns, keyboard/vim/mouse)",
            "owner": "PAR-15",
            "related_owners": ["PAR-16"],
            "linked_behaviors": ["COMP-037", "COMP-025"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/ui/tui.ts, src/ui/board.ts, src/ui/unified-view.ts",
        },
        {
            "id": "TUI-task-viewer-search",
            "kind": "tui-screen",
            "name": "Task viewer and search view with filters",
            "owner": "PAR-15",
            "related_owners": ["PAR-09"],
            "linked_behaviors": ["COMP-037", "COMP-030", "COMP-033"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/ui/task-viewer-with-search.ts, src/ui/components/filter-*.ts",
        },
        {
            "id": "TUI-task-composer",
            "kind": "tui-screen",
            "name": "Task composer and editor handoff",
            "owner": "PAR-15",
            "related_owners": ["PAR-03"],
            "linked_behaviors": ["COMP-037", "COMP-014"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/ui/components/task-composer.ts, src/ui/task-lifecycle.ts",
        },
        {
            "id": "TUI-task-questions",
            "kind": "tui-screen",
            "name": "Task questions and decision prompt",
            "owner": "PAR-16",
            "related_owners": ["PAR-11"],
            "linked_behaviors": ["COMP-037", "COMP-044"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/ui/components/task-questions.ts, src/ui/components/question-decision.ts",
        },
        {
            "id": "TUI-overview",
            "kind": "tui-screen",
            "name": "Project statistics overview TUI",
            "owner": "PAR-16",
            "related_owners": ["PAR-09"],
            "linked_behaviors": ["COMP-037"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/ui/overview-tui.ts",
        },
        {
            "id": "TUI-workspace-records",
            "kind": "tui-screen",
            "name": "Workspace documents and decisions records TUI",
            "owner": "PAR-16",
            "related_owners": ["PAR-17", "PAR-10", "PAR-11"],
            "linked_behaviors": ["COMP-037", "COMP-043", "COMP-028"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/ui/workspace-records.ts, src/ui/markdown-document.ts",
        },
        {
            "id": "TUI-popups",
            "kind": "tui-screen",
            "name": "Confirm, filter and help popups",
            "owner": "PAR-15",
            "related_owners": ["PAR-16"],
            "linked_behaviors": ["COMP-037"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/ui/components/confirm-popup.ts, filter-popup.ts, help-popup.ts",
        },
    ]


def ui_surfaces() -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    pages = [
        ("/tasks", "PAR-14", ["PAR-13", "PAR-03"], ["COMP-038"]),
        ("/board", "PAR-14", ["PAR-13"], ["COMP-038"]),
        ("/milestones", "PAR-14", ["PAR-13", "PAR-06"], ["COMP-038", "COMP-026"]),
        ("/drafts", "PAR-14", ["PAR-13", "PAR-05"], ["COMP-038", "COMP-019"]),
        ("/documentation", "PAR-14", ["PAR-10"], ["COMP-038", "COMP-028"]),
        ("/documentation/*", "PAR-14", ["PAR-10"], ["COMP-038", "COMP-028"]),
        ("/decisions", "PAR-14", ["PAR-11"], ["COMP-038", "COMP-027"]),
        ("/decisions/*", "PAR-14", ["PAR-11"], ["COMP-038", "COMP-027"]),
        ("/statistics", "PAR-14", ["PAR-13"], ["COMP-038"]),
        ("/settings", "PAR-14", ["PAR-13", "PAR-02"], ["COMP-038", "COMP-007"]),
    ]
    page_entries = [
        {
            "id": "UI-PAGE-" + page.strip("/").replace("/", "-").replace("*", "wildcard"),
            "kind": "ui-page",
            "route": page,
            "owner": owner,
            "related_owners": related,
            "linked_behaviors": comps,
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/server/index.ts:114-127, src/web/App.tsx",
        }
        for page, owner, related, comps in pages
    ]
    page_entries.extend(
        [
            {
                "id": "UI-PAGE-workspace-overview",
                "kind": "ui-page",
                "route": "/workspace/ (overview, projects, documentation, decisions)",
                "owner": "PAR-17",
                "related_owners": ["PAR-14"],
                "linked_behaviors": ["COMP-043", "COMP-038"],
                "status": "SOURCE_OBSERVED",
                "provenance": "snapshot src/web/main.tsx:15, src/web/components/Workspace*.tsx",
            },
            {
                "id": "UI-PAGE-static-export",
                "kind": "ui-page",
                "route": "exported static site (read-only browser export)",
                "owner": "PAR-18",
                "related_owners": ["PAR-14", "PAR-19"],
                "linked_behaviors": ["COMP-045", "COMP-038"],
                "status": "SOURCE_OBSERVED",
                "provenance": "snapshot src/server/browser-export.ts, src/server/browser-export-assets.ts",
            },
        ]
    )
    flows = [
        ("UI-FLOW-task-detail", "Task list, deep link, task panel and edit with unsaved-change guard", "PAR-14", ["PAR-03"], ["COMP-038"]),
        ("UI-FLOW-board-dnd", "Board drag-and-drop and reorder", "PAR-14", ["PAR-06", "PAR-13"], ["COMP-038", "COMP-025"]),
        ("UI-FLOW-search", "Search dialog over shared search index", "PAR-14", ["PAR-09", "PAR-13"], ["COMP-038", "COMP-029"]),
        ("UI-FLOW-questions", "Task questions and answer-to-decision promotion", "PAR-14", ["PAR-11", "PAR-13"], ["COMP-038", "COMP-044"]),
        ("UI-FLOW-cleanup", "Cleanup preview/execute and duplicate ID repair", "PAR-21", ["PAR-14", "PAR-19"], ["COMP-045", "COMP-038"]),
        ("UI-FLOW-settings", "Settings page, theme toggle and open-in-editor integration", "PAR-14", ["PAR-02", "PAR-13"], ["COMP-038", "COMP-007"]),
        ("UI-FLOW-records", "Documents and decisions browser pages and archive actions", "PAR-14", ["PAR-10", "PAR-11", "PAR-13"], ["COMP-038", "COMP-027", "COMP-028"]),
    ]
    flow_entries = [
        {
            "id": flow_id,
            "kind": "ui-flow",
            "name": name,
            "owner": owner,
            "related_owners": related,
            "linked_behaviors": comps,
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/web/components and src/server routes",
        }
        for flow_id, name, owner, related, comps in flows
    ]
    return page_entries, flow_entries


def output_formats() -> list[dict[str, Any]]:
    return [
        {
            "id": "FORMAT-cli-plain",
            "name": "CLI plain text",
            "owner": "PAR-09",
            "related_owners": ["PAR-03", "PAR-10", "PAR-11"],
            "linked_behaviors": ["COMP-031", "COMP-033"],
            "status": "RUNTIME_OBSERVED",
            "provenance": "snapshot src/formatters/task-plain-text.ts, decision-plain-text.ts; oracle --plain output",
        },
        {
            "id": "FORMAT-cli-json",
            "name": "CLI versioned JSON (schemaVersion:1, kind)",
            "owner": "PAR-09",
            "related_owners": ["PAR-08", "PAR-13"],
            "linked_behaviors": ["COMP-031", "COMP-032"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/formatters/json-output.ts, CLI --json flags",
        },
        {
            "id": "FORMAT-cli-watch-stream",
            "name": "CLI JSON watch stream (pretty concatenated JSON per change)",
            "owner": "PAR-08",
            "related_owners": ["PAR-09"],
            "linked_behaviors": ["COMP-032", "COMP-033"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/commands/watch-json.ts, src/cli.ts:3096",
        },
        {
            "id": "FORMAT-markdown-task-doc",
            "name": "Backlog Markdown task/document/decision files with YAML frontmatter",
            "owner": "PAR-03",
            "related_owners": ["PAR-10", "PAR-11"],
            "linked_behaviors": ["COMP-003", "COMP-004", "COMP-005", "COMP-006", "COMP-027"],
            "status": "RUNTIME_OBSERVED",
            "provenance": "snapshot src/markdown/*.ts; oracle task create/view/edit fixture files",
        },
        {
            "id": "FORMAT-board-kanban",
            "name": "Terminal Kanban board and interactive views",
            "owner": "PAR-15",
            "related_owners": ["PAR-16"],
            "linked_behaviors": ["COMP-037"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/board.ts, src/ui/tui.ts",
        },
        {
            "id": "FORMAT-browser-spa",
            "name": "Browser SPA bundled by Bun HTML bundle",
            "owner": "PAR-14",
            "related_owners": ["PAR-13"],
            "linked_behaviors": ["COMP-038", "COMP-040"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/web/index.html, src/server/index.ts:31-52",
        },
        {
            "id": "FORMAT-browser-static-export",
            "name": "Static browser export with asset manifest",
            "owner": "PAR-18",
            "related_owners": ["PAR-14", "PAR-19"],
            "linked_behaviors": ["COMP-045"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/server/browser-export.ts, browser-export-assets.ts",
        },
        {
            "id": "FORMAT-mcp-jsonrpc",
            "name": "MCP JSON-RPC over stdio",
            "owner": "PAR-12",
            "related_owners": ["PAR-17"],
            "linked_behaviors": ["COMP-041", "COMP-042"],
            "status": "RUNTIME_OBSERVED",
            "provenance": "snapshot src/mcp/server.ts; oracle mcp start stdio probe",
        },
        {
            "id": "FORMAT-instructions-markdown",
            "name": "Agent workflow guides and instructions markdown",
            "owner": "PAR-12",
            "related_owners": [],
            "linked_behaviors": ["COMP-041", "COMP-042"],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/guidelines/**/*.md, src/commands/instructions.ts",
        },
        {
            "id": "FORMAT-shell-completions",
            "name": "Shell completion scripts (bash/zsh/fish/PowerShell)",
            "owner": "PAR-20",
            "related_owners": ["PAR-02"],
            "linked_behaviors": [],
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot src/commands/completion.ts, completions/",
        },
    ]


def flow_surfaces() -> list[dict[str, Any]]:
    flows = [
        ("FLOW-bootstrap", "Initialize project, resolve backlog root and config", "PAR-02", ["PAR-19"], ["COMP-001", "COMP-002", "COMP-006", "COMP-007"]),
        ("FLOW-task-crud", "Create, view and edit tasks with Markdown preservation", "PAR-03", ["PAR-04", "PAR-07"], ["COMP-003", "COMP-014", "COMP-012", "COMP-034"]),
        ("FLOW-task-content", "Acceptance criteria, DoD, plan, notes, comments and batch edit", "PAR-04", ["PAR-03"], ["COMP-015", "COMP-016", "COMP-017", "COMP-018"]),
        ("FLOW-drafts-lifecycle", "Draft create/edit/list/view, promote and demote", "PAR-05", ["PAR-03"], ["COMP-019"]),
        ("FLOW-archive-delete", "Archive, restore and delete tasks/records with link cleanup", "PAR-05", ["PAR-10", "PAR-11", "PAR-19"], ["COMP-020", "COMP-021", "COMP-027"]),
        ("FLOW-planning", "Dependencies, subtasks, ordering, ready and milestones", "PAR-06", ["PAR-09", "PAR-15"], ["COMP-022", "COMP-023", "COMP-024", "COMP-025", "COMP-026"]),
        ("FLOW-search-filter", "Fuzzy search, filters, public JSON schema and ordering", "PAR-09", ["PAR-08", "PAR-14"], ["COMP-029", "COMP-030", "COMP-031"]),
        ("FLOW-git-write", "Auto-commit, worktree/create locks and failure effects", "PAR-07", ["PAR-03"], ["COMP-010", "COMP-011", "COMP-034", "COMP-036", "COMP-046"]),
        ("FLOW-branch-read", "Branch-aware reading, branch window and live watch cancellation", "PAR-08", ["PAR-07"], ["COMP-032", "COMP-033", "COMP-035"]),
        ("FLOW-doc-decision", "Documents by ID/path and project decisions lifecycle", "PAR-10", ["PAR-11", "PAR-17"], ["COMP-027", "COMP-028"]),
        ("FLOW-questions", "Task questions, answers and promotion to decisions", "PAR-11", ["PAR-03"], ["COMP-044"]),
        ("FLOW-mcp-agent", "MCP stdio tools/resources, roots and agent instructions", "PAR-12", ["PAR-17", "PAR-02"], ["COMP-041", "COMP-042"]),
        ("FLOW-http-realtime", "Local browser HTTP API, Host/Origin boundary, WebSocket and SSE", "PAR-13", ["PAR-14", "PAR-17", "PAR-21"], ["COMP-039", "COMP-040"]),
        ("FLOW-browser-ux", "Browser tasks/board/records workflows and maintenance flows", "PAR-14", ["PAR-21", "PAR-18"], ["COMP-038", "COMP-045"]),
        ("FLOW-workspace", "Workspace manifest, project selection, workspace records and MCP", "PAR-17", ["PAR-12", "PAR-14", "PAR-16"], ["COMP-043", "COMP-028", "COMP-042"]),
        ("FLOW-export-share", "Board Markdown export, README and static browser export", "PAR-18", ["PAR-19", "PAR-21"], ["COMP-045"]),
        ("FLOW-doctor-repair", "Doctor, duplicate repair and cleanup across CLI/web", "PAR-19", ["PAR-21", "PAR-02"], ["COMP-045"]),
        ("FLOW-tui-task-board", "Interactive TUI task board and task operations", "PAR-15", ["PAR-16"], ["COMP-037", "COMP-033"]),
        ("FLOW-tui-planning-records", "TUI planning, overview, records and workspace screens", "PAR-16", ["PAR-15", "PAR-17"], ["COMP-037", "COMP-044"]),
        ("FLOW-distribution", "Completion scripts, packaging and honest build identity", "PAR-20", ["PAR-02"], []),
        ("FLOW-maintenance-http", "HTTP maintenance endpoints and Web repair/cleanup journeys", "PAR-21", ["PAR-19", "PAR-14"], ["COMP-045", "COMP-038"]),
    ]
    return [
        {
            "id": flow_id,
            "kind": "flow",
            "name": name,
            "owner": owner,
            "related_owners": related,
            "linked_behaviors": comps,
            "status": "SOURCE_OBSERVED",
            "provenance": "snapshot CLI/source surfaces and seed behavior linkage",
        }
        for flow_id, name, owner, related, comps in flows
    ]


def load_behaviors(seed_csv: Path) -> list[dict[str, Any]]:
    with seed_csv.open(encoding="utf-8-sig", newline="") as handle:
        rows = list(csv.DictReader(handle))
    behaviors = []
    for row in rows:
        owners = [item.strip() for item in row["proposal_keys"].split(";") if item.strip()]
        tasks = sorted({PAR_TO_HDB[owner] for owner in owners if owner in PAR_TO_HDB})
        sources = [item.strip() for item in row["sources"].split(";") if item.strip()]
        tests = [item.strip() for item in row["tests"].split(";") if item.strip()]
        snapshot_sources = []
        for url in sources + tests:
            marker = "/blob/" + COMMIT + "/"
            if marker in url:
                snapshot_sources.append(url.split(marker, 1)[1])
        behaviors.append(
            {
                "behavior_id": row["behavior_id"],
                "family": row["family"],
                "behavior": row["behavior"],
                "baseline_commit": row["baseline_commit"],
                "observation_status": row["observation_status"],
                "execution_status": row["execution_status"],
                "rust_status": row["rust_status"],
                "owners": owners,
                "hdb_tasks": tasks,
                "sources": sources,
                "snapshot_sources": sorted(set(snapshot_sources)),
                "tests": tests,
                "linked_surfaces": [],
            }
        )
    return behaviors


UNIT_OWNER_MAP = [
    ("scripts/", "PAR-20", ["PAR-02", "PAR-19"], []),
    ("src/agent-instructions.ts", "PAR-12", ["PAR-02"], ["COMP-041", "COMP-042"]),
    ("src/board.ts", "PAR-15", ["PAR-16"], ["COMP-037"]),
    ("src/cli.ts", "PAR-02", ["PAR-03", "PAR-09", "PAR-12", "PAR-13", "PAR-18", "PAR-19", "PAR-20"], ["COMP-001", "COMP-002", "COMP-009", "COMP-031", "COMP-032", "COMP-033"]),
    ("src/commands/", "PAR-02", ["PAR-03", "PAR-09", "PAR-12", "PAR-18", "PAR-19", "PAR-20"], ["COMP-001", "COMP-031", "COMP-033", "COMP-041"]),
    ("src/completions/", "PAR-20", ["PAR-02"], []),
    ("src/constants/", "PAR-02", [], ["COMP-007", "COMP-008"]),
    ("src/core/", "PAR-03", ["PAR-02", "PAR-04", "PAR-05", "PAR-06", "PAR-07", "PAR-09", "PAR-10", "PAR-11", "PAR-17"], ["COMP-003", "COMP-014", "COMP-019", "COMP-022", "COMP-027", "COMP-029", "COMP-043", "COMP-044"]),
    ("src/file-system/", "PAR-02", ["PAR-07", "PAR-17", "PAR-19"], ["COMP-002", "COMP-007", "COMP-010", "COMP-034", "COMP-035", "COMP-043"]),
    ("src/formatters/", "PAR-09", ["PAR-03", "PAR-10", "PAR-11"], ["COMP-031"]),
    ("src/git/", "PAR-07", ["PAR-08"], ["COMP-010", "COMP-011", "COMP-034", "COMP-035", "COMP-036"]),
    ("src/guidelines/", "PAR-12", ["PAR-02"], ["COMP-041", "COMP-042"]),
    ("src/index.ts", "PAR-20", ["PAR-02"], []),
    ("src/markdown/", "PAR-03", ["PAR-04", "PAR-10", "PAR-11"], ["COMP-003", "COMP-004", "COMP-005", "COMP-006", "COMP-027"]),
    ("src/mcp/", "PAR-12", ["PAR-17", "PAR-10", "PAR-11", "PAR-06", "PAR-03", "PAR-04", "PAR-05", "PAR-09"], ["COMP-041", "COMP-042"]),
    ("src/readme.ts", "PAR-18", ["PAR-19"], ["COMP-045"]),
    ("src/server/", "PAR-13", ["PAR-14", "PAR-17", "PAR-18", "PAR-21"], ["COMP-038", "COMP-039", "COMP-040", "COMP-045"]),
    ("src/types/", "PAR-02", ["PAR-03", "PAR-09"], ["COMP-006", "COMP-031"]),
    ("src/ui/", "PAR-15", ["PAR-16", "PAR-09", "PAR-11", "PAR-17"], ["COMP-037", "COMP-033", "COMP-044"]),
    ("src/utils/", "PAR-02", ["PAR-05", "PAR-13", "PAR-19"], ["COMP-001", "COMP-002", "COMP-009", "COMP-040"]),
    ("src/web/", "PAR-14", ["PAR-21", "PAR-17", "PAR-10", "PAR-11"], ["COMP-038", "COMP-045"]),
]


def map_unit(unit_obj: Any) -> dict[str, Any]:
    if isinstance(unit_obj, dict):
        unit = unit_obj.get("id", "")
        meta = {
            "status": unit_obj.get("status"),
            "readiness": unit_obj.get("readiness"),
            "loc": unit_obj.get("loc"),
            "files_count": len(unit_obj.get("files", [])),
            "risks_count": len(unit_obj.get("risks", [])),
        }
    else:
        unit = str(unit_obj)
        meta = {}
    for prefix, owner, related, comps in UNIT_OWNER_MAP:
        if unit == prefix or unit.startswith(prefix):
            mapped = {
                "unit": unit,
                "owner": owner,
                "related_owners": related,
                "linked_behaviors": comps,
                "hdb_tasks": sorted(
                    {PAR_TO_HDB[par] for par in [owner, *related] if par in PAR_TO_HDB}
                ),
            }
            mapped.update(meta)
            return mapped
    mapped = {
        "unit": unit,
        "owner": "PAR-02",
        "related_owners": [],
        "linked_behaviors": [],
        "hdb_tasks": [PAR_TO_HDB["PAR-02"]],
    }
    mapped.update(meta)
    return mapped


def build_derived(derived_source: Path, parity_dir: Path) -> dict[str, Any]:
    target = parity_dir / "derived"
    target.mkdir(parents=True, exist_ok=True)
    analyze_src = derived_source / "analyze.json"
    obligations_src = derived_source / "obligations.json"
    shutil.copyfile(analyze_src, target / "analyze.json")
    shutil.copyfile(obligations_src, target / "obligations.json")
    analyze = json.loads(analyze_src.read_text(encoding="utf-8"))
    obligations = json.loads(obligations_src.read_text(encoding="utf-8"))
    units = [map_unit(unit_path) for unit_path in analyze.get("units", [])]
    family_links = {
        "export": {
            "owners": ["PAR-03", "PAR-09", "PAR-12", "PAR-13", "PAR-20"],
            "linked_behaviors": ["COMP-014", "COMP-029", "COMP-031", "COMP-039", "COMP-041"],
        },
        "command": {
            "owners": ["PAR-02", "PAR-03", "PAR-05", "PAR-09", "PAR-12", "PAR-19", "PAR-20"],
            "linked_behaviors": ["COMP-001", "COMP-009", "COMP-031", "COMP-032", "COMP-044", "COMP-045"],
        },
        "flag": {
            "owners": ["PAR-02", "PAR-03", "PAR-04", "PAR-06", "PAR-09", "PAR-12", "PAR-13"],
            "linked_behaviors": ["COMP-015", "COMP-016", "COMP-017", "COMP-018", "COMP-031"],
        },
        "route": {
            "owners": ["PAR-13", "PAR-14", "PAR-17", "PAR-21"],
            "linked_behaviors": ["COMP-039", "COMP-040", "COMP-045"],
        },
        "env": {
            "owners": ["PAR-02", "PAR-14", "PAR-17", "PAR-18"],
            "linked_behaviors": ["COMP-043", "COMP-045"],
        },
        "error-path": {
            "owners": ["PAR-03", "PAR-07", "PAR-13", "PAR-19", "PAR-21"],
            "linked_behaviors": ["COMP-012", "COMP-036", "COMP-040", "COMP-045"],
        },
    }
    families = []
    for family in obligations.get("families", []):
        links = family_links.get(family["family"], {"owners": [], "linked_behaviors": []})
        families.append(
            {
                "family": family["family"],
                "completeness": family["completeness"],
                "count": family["count"],
                "reason": family.get("reason"),
                "detectors": family.get("detectors", []),
                "owners": links["owners"],
                "hdb_tasks": sorted(
                    {PAR_TO_HDB[par] for par in links["owners"] if par in PAR_TO_HDB}
                ),
                "linked_behaviors": links["linked_behaviors"],
                "unknown_or_partial": family["completeness"] != "complete",
            }
        )
    route_unresolved = [
        item for item in obligations.get("unresolved", []) if item.get("family") == "route"
    ]
    route_sites = [
        {"site": item.get("site"), "reason": item.get("reason")}
        for item in route_unresolved
        if item.get("site")
    ]
    derived = {
        "schema": "hodei-boards/derived-inventory@1",
        "tool": {
            "name": "rust-anything",
            "version": "5.2.0",
            "commit": "c77173a8d7ab8f6f4a7d6ea6ce8ea1abfae3ede9",
            "executable_sha256": "3d62137065957db20f13c664786060d1c3332f29dc0fa43d91cd68c24330d237",
        },
        "baseline": {
            "commit": COMMIT,
            "source_digest": SOURCE_DIGEST,
        },
        "provenance": {
            "commands": [
                "rust-anything analyze <lab/backlog-md-oracle> --json",
                "rust-anything obligations <lab/backlog-md-oracle> --json",
            ],
            "raw_files": {
                "analyze.json": {"sha256": sha256_file(target / "analyze.json"), "bytes": (target / "analyze.json").stat().st_size},
                "obligations.json": {"sha256": sha256_file(target / "obligations.json"), "bytes": (target / "obligations.json").stat().st_size},
            },
        },
        "analyze": {
            "summary": analyze.get("summary", {}),
            "units": units,
        },
        "obligations": {
            "shape": obligations.get("shape"),
            "families": families,
            "route_unresolved_count": len(route_unresolved),
            "route_unresolved_sites": route_sites,
            "manual_http_inventory_covers": "all routes listed in compat/parity/surfaces.json (http_endpoints); Bun.serve handlers at src/server/index.ts:345 are declared unenumerable by the detector",
        },
        "non_claims": [
            "obligations without blockers does not prove full parity",
            "N/N recorded captures cover only the recorded cases and do not prove full parity",
            "analyze and obligations are derived discovery inventory, not acceptance evidence",
            "route family count 0 with completeness unknown is a detector limitation, not absence of HTTP routes or Bun.serve handlers",
            "families marked partial or unknown remain covered by the manual survey in surfaces.json; unenumerated sites stay visible in raw obligations.json",
        ],
    }
    (target / "derived-index.json").write_text(
        json.dumps(derived, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    return derived


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=str(Path(__file__).resolve().parents[3]))
    parser.add_argument("--workspace", default="/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards")
    parser.add_argument("--intake", default="/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/intake-hodei-boards-2026-12-16/hodei-boards")
    parser.add_argument("--derived-source", default="/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/ra-derived")
    args = parser.parse_args()
    repo = Path(args.repo)
    workspace = Path(args.workspace)
    intake = Path(args.intake)
    parity = repo / "compat" / "parity"
    parity.mkdir(parents=True, exist_ok=True)
    oracle_bin = str(workspace / "lab" / "oracle-bin" / "backlog-oracle-236629be")
    cli_nodes, cli_count, option_count = extract_cli(oracle_bin)
    endpoints = http_endpoints()
    ui_pages, ui_flows = ui_surfaces()
    surfaces = {
        "schema": "hodei-boards/parity-surfaces@1",
        "baseline": {
            "commit": COMMIT,
            "package": "backlog.md",
            "package_version": "1.57.4",
            "source_digest": SOURCE_DIGEST,
            "oracle_lock": "compat/oracle.lock",
        },
        "generated_by": "compat/parity/tools/build_inventory.py (laboratory generator; versioned artifacts are authoritative for offline validation)",
        "counts": {
            "cli_nodes": cli_count,
            "cli_options": option_count,
            "http_endpoints": len(endpoints),
            "mcp_tools_standalone_runtime": 31,
            "mcp_tools_workspace_source": 13,
            "mcp_resources": 5,
            "mcp_prompts": 0,
            "events": len(event_surfaces()),
            "tui_screens": len(tui_surfaces()),
            "ui_pages": len(ui_pages),
            "ui_flows": len(ui_flows),
            "output_formats": len(output_formats()),
            "flows": len(flow_surfaces()),
        },
        "cli": {"nodes": cli_nodes},
        "output_formats": output_formats(),
        "http_endpoints": endpoints,
        "mcp": mcp_surfaces(),
        "events": event_surfaces(),
        "tui_screens": tui_surfaces(),
        "ui_pages": ui_pages,
        "ui_flows": ui_flows,
        "flows": flow_surfaces(),
        "discovered_surface_gaps": [
            "TUI keybindings, mouse and terminal-width behavior (seed COMP-037 remains DISCOVERED)",
            "React interaction details such as DnD, shortcuts and unsaved-change guards (seed COMP-038 remains DISCOVERED)",
            "Export/doctor/cleanup exact output formats (seed COMP-045 remains DISCOVERED)",
            "Bundled prebuilt npm binary backlog.md-linux-x64@1.55.3 is outside the pinned source snapshot and is not inventoried as oracle behavior",
            "Runtime-only workspace MCP tool list is source-observed, not runtime-probed; standalone runtime probe returned 31 tools",
        ],
    }
    behaviors = load_behaviors(intake / "parity" / "parity.csv")
    surface_owners: dict[str, list[str]] = {}
    all_surface_groups = [
        cli_nodes,
        output_formats(),
        endpoints,
        surfaces["mcp"]["tools"],
        surfaces["mcp"]["resources"],
        surfaces["events"],
        surfaces["tui_screens"],
        ui_pages,
        ui_flows,
        surfaces["flows"],
    ]
    for group in all_surface_groups:
        for item in group:
            for comp in item.get("linked_behaviors", []):
                surface_owners.setdefault(comp, []).append(item["id"])
    for behavior in behaviors:
        behavior["linked_surfaces"] = sorted(surface_owners.get(behavior["behavior_id"], []))
    discovered = [
        {
            "behavior_id": behavior["behavior_id"],
            "family": behavior["family"],
            "behavior": behavior["behavior"],
            "owners": behavior["owners"],
            "hdb_tasks": behavior["hdb_tasks"],
            "observation_status": behavior["observation_status"],
        }
        for behavior in behaviors
        if behavior["observation_status"] == "DISCOVERED"
    ]
    behavior_doc = {
        "schema": "hodei-boards/parity-behaviors@1",
        "baseline": {"commit": COMMIT, "source": "intake parity/parity.csv seeds (not the denominator)"},
        "seed_count": len(behaviors),
        "seed_note": "The 46 seed rows are seeds; full surface coverage is in surfaces.json and derived-index.json.",
        "parity_owner_to_hdb": PAR_TO_HDB,
        "counts_by_observation": {
            status: sum(1 for row in behaviors if row["observation_status"] == status)
            for status in sorted({row["observation_status"] for row in behaviors})
        },
        "discovered_pending": discovered,
        "behaviors": behaviors,
    }
    surfaces["pending_discovered"] = {
        "seed_behaviors": [item["behavior_id"] for item in discovered],
        "surface_gaps": surfaces["discovered_surface_gaps"],
    }
    (parity / "surfaces.json").write_text(
        json.dumps(surfaces, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    (parity / "behaviors.json").write_text(
        json.dumps(behavior_doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    derived = build_derived(Path(args.derived_source), parity)
    print(
        json.dumps(
            {
                "surfaces": surfaces["counts"],
                "behaviors": behavior_doc["seed_count"],
                "discovered": len(discovered),
                "derived_units": len(derived["analyze"]["units"]),
                "derived_families": len(derived["obligations"]["families"]),
                "derived_route_unresolved": derived["obligations"]["route_unresolved_count"],
            },
            indent=2,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
