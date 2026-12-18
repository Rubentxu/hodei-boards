#!/usr/bin/env python3
"""Independence probe for HDB-28 (AC7 / RA2-01).

Runs a declared subset of the committed corpus (CLI task roundtrip, search,
MCP tools/list and the embedded web index) against the INSTALLED candidate
only, with Bun/Node absent from PATH. The pinned oracle is never executed
in this probe. Passing without bun/node in PATH demonstrates fallback zero
for the exercised backend/CLI/TUI-adjacent surfaces; the React client is
declared separately (embedded assets served by the candidate itself).

  python3 compat/evidence/hdb-28/run_independence.py \
      --prefix /tmp/hdb28-install --repo-root .
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def restricted_path(extra_bin: Path) -> str:
    dirs = [str(extra_bin), "/usr/bin", "/bin"]
    return ":".join(dirs)


def find_executable(name: str, path: str) -> str | None:
    for entry in path.split(":"):
        candidate = Path(entry) / name
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return str(candidate)
    return None


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--prefix", required=True)
    parser.add_argument("--repo-root", default=".")
    parser.add_argument("--out", default="compat/evidence/hdb-28/independence.json")
    ns = parser.parse_args()

    binary = Path(ns.prefix).resolve() / "bin" / "hodei-boards"
    repo = Path(ns.repo_root).resolve()
    path_env = restricted_path(binary.parent)
    env = {
        "PATH": path_env,
        "HOME": str(Path.home()),
        "NO_COLOR": "1",
        "TZ": "UTC",
        "LC_ALL": "C.UTF-8",
    }

    absence = {
        "PATH": path_env,
        "bun_found_in_restricted_path": find_executable("bun", path_env),
        "node_found_in_restricted_path": find_executable("node", path_env),
        "bun_found_in_inherited_path": shutil.which("bun"),
        "node_found_in_inherited_path": shutil.which("node"),
    }

    work = Path(tempfile.mkdtemp(prefix="hdb28-independence-"))
    fixture = work / "project"
    shutil.copytree(repo / "compat/fixtures/minimal-project", fixture)

    def run(args: list[str], input_text: str | None = None) -> dict:
        proc = subprocess.run(
            [str(binary), *args],
            cwd=str(fixture),
            env=env,
            input=input_text,
            capture_output=True,
            text=True,
            timeout=60,
        )
        return {
            "argv": args,
            "exit_code": proc.returncode,
            "stdout_head": proc.stdout[:800],
            "stderr_head": proc.stderr[:300],
            "ok": proc.returncode == 0,
        }

    steps: list[dict] = []
    steps.append({**run(["--version"]), "name": "version"})
    steps.append({**run(["task", "create", "Independence probe task", "--plain"]), "name": "task_create"})
    steps.append({**run(["task", "list", "--plain"]), "name": "task_list"})
    steps.append({**run(["task", "view", "TASK-1", "--plain"]), "name": "task_view"})
    steps.append({**run(["search", "independence", "--plain"]), "name": "search"})
    steps.append({**run(["completion", "__complete", "hodei-boards task ", "19"]), "name": "completion_complete"})

    init = (
        '{"jsonrpc":"2.0","id":1,"method":"initialize","params":'
        '{"protocolVersion":"2024-11-05","capabilities":{},'
        '"clientInfo":{"name":"hdb28-probe","version":"1"}}}'
    )
    listed = (
        '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}'
    )
    mcp_run = run(
        ["mcp", "start"],
        input_text=init + "\n" + listed + "\n",
    )
    mcp_ok = "task_list" in mcp_run["stdout_head"] or "tools" in mcp_run["stdout_head"]
    steps.append({**mcp_run, "name": "mcp_tools_list", "tools_present": mcp_ok})

    port = free_port()
    server = subprocess.Popen(
        [str(binary), "browser", "--host", "127.0.0.1", "--port", str(port)],
        cwd=str(fixture),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    web_ok = False
    web_detail = {"port": port}
    try:
        deadline = time.time() + 20
        while time.time() < deadline:
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/", timeout=3) as resp:
                    body = resp.read().decode("utf-8", "replace")
                web_ok = "chunk-" in body
                web_detail["index_bytes"] = len(body)
                break
            except Exception:
                if server.poll() is not None:
                    break
                time.sleep(0.25)
    finally:
        server.terminate()
        try:
            server.wait(timeout=5)
        except subprocess.TimeoutExpired:
            server.kill()
    steps.append({"name": "web_index_loopback", "ok": web_ok, **web_detail})

    all_ok = (
        absence["bun_found_in_restricted_path"] is None
        and absence["node_found_in_restricted_path"] is None
        and all(s.get("ok") for s in steps)
    )
    report = {
        "schema": "hodei-boards/hdb28-independence@1",
        "task": "HDB-28",
        "corpus_subset": [
            "CLI --version",
            "task create/list/view (minimal-project fixture copy)",
            "search",
            "completion __complete",
            "MCP stdio initialize + tools/list",
            "embedded web index over loopback",
        ],
        "oracle_executed": False,
        "environment": absence,
        "binary": str(binary),
        "binary_sha256": sha256(binary) if binary.is_file() else None,
        "steps": steps,
        "fallback_zero": bool(all_ok),
        "note": (
            "Candidate executed with Bun/Node absent from PATH (restricted PATH recorded above). "
            "React client assets are embedded in the candidate binary and served by it; "
            "no Node/Bun runtime participates."
        ),
    }
    out = Path(ns.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(report, indent=1, ensure_ascii=False) + "\n")
    print(json.dumps({"fallback_zero": all_ok, "steps": [(s["name"], s.get("ok")) for s in steps]}))
    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main())
