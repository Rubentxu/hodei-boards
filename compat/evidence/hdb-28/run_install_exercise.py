#!/usr/bin/env python3
"""Install exercise for HDB-28 (AC1): exercises the INSTALLED binary.

Expects an installation prefix produced by packaging/install.sh, e.g.
  sh packaging/install.sh <release-binary> /tmp/hdb28-install
  python3 compat/evidence/hdb-28/run_install_exercise.py \
      --prefix /tmp/hdb28-install --repo-root .

Covers --version/--help identity, a task create/list/view/search roundtrip
from the installed binary, the declared tasks/milestones aliases, shell
completions (installed __complete probes plus `completion install` into a
temporary HOME), and the embedded web client served over loopback only.
No external network is used: the web checks bind and fetch 127.0.0.1.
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


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def run(binary: Path, args: list[str], cwd: Path, env: dict | None = None) -> dict:
    proc = subprocess.run(
        [str(binary), *args],
        cwd=str(cwd),
        env=env or {**os.environ, "NO_COLOR": "1", "TZ": "UTC"},
        capture_output=True,
        text=True,
        timeout=60,
    )
    return {
        "argv": args,
        "exit_code": proc.returncode,
        "stdout_head": proc.stdout[:600],
        "stderr_head": proc.stderr[:300],
        "ok": proc.returncode == 0,
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--prefix", required=True)
    parser.add_argument("--repo-root", default=".")
    parser.add_argument("--out", default="compat/evidence/hdb-28/install-exercise.json")
    ns = parser.parse_args()

    binary = Path(ns.prefix).resolve() / "bin" / "hodei-boards"
    repo = Path(ns.repo_root).resolve()
    checks: list[dict] = []

    def check(name: str, ok: bool, detail: dict) -> None:
        checks.append({"name": name, "ok": bool(ok), **detail})

    check("installed_binary_exists", binary.is_file(), {"path": str(binary)})
    digest = sha256(binary) if binary.is_file() else None

    work = Path(tempfile.mkdtemp(prefix="hdb28-install-"))
    fixture = work / "project"
    shutil.copytree(repo / "compat/fixtures/minimal-project", fixture)
    subprocess.run(["git", "init", "-q", "-b", "compat", "."], cwd=fixture, check=True)
    subprocess.run(["git", "add", "-A"], cwd=fixture, check=True)
    subprocess.run(
        ["git", "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qm", "chore: base"],
        cwd=fixture,
        check=True,
    )

    version = run(binary, ["--version"], fixture)
    check("version_identity", version["ok"] and "hodei-boards 0.1.0 (revision " in version["stdout_head"], version)
    help_run = run(binary, ["--help"], fixture)
    check("help_identity", help_run["ok"] and "completion install" in help_run["stdout_head"], help_run)

    created = run(binary, ["task", "create", "Install exercise task", "--plain"], fixture)
    check("task_create", created["ok"] and "TASK-1" in created["stdout_head"], created)
    listed = run(binary, ["task", "list", "--plain"], fixture)
    check("task_list", listed["ok"] and "TASK-1" in listed["stdout_head"], listed)
    viewed = run(binary, ["task", "view", "TASK-1", "--plain"], fixture)
    check("task_view", viewed["ok"] and "Install exercise task" in viewed["stdout_head"], viewed)
    searched = run(binary, ["search", "exercise", "--plain"], fixture)
    check("search", searched["ok"] and "TASK-1" in searched["stdout_head"], searched)

    alias_tasks = run(binary, ["tasks", "list", "--plain"], fixture)
    check("alias_tasks", alias_tasks["ok"] and "TASK-1" in alias_tasks["stdout_head"], alias_tasks)
    alias_milestones = run(binary, ["milestones", "list", "--plain"], fixture)
    check("alias_milestones", alias_milestones["ok"] and "milestones" in alias_milestones["stdout_head"].lower(), alias_milestones)

    complete_top = run(binary, ["completion", "__complete", "hodei-boards ", "15"], fixture)
    check("completion_complete_top", complete_top["ok"] and "task" in complete_top["stdout_head"], complete_top)
    complete_sub = run(binary, ["completion", "__complete", "hodei-boards task ", "19"], fixture)
    check("completion_complete_subcommands", complete_sub["ok"] and "list" in complete_sub["stdout_head"], complete_sub)

    home = work / "home"
    home.mkdir()
    env = {**os.environ, "HOME": str(home), "NO_COLOR": "1"}
    installed = run(binary, ["completion", "install", "--shell", "bash"], fixture, env=env)
    script_path = home / ".local/share/bash-completion/completions/hodei-boards"
    script_ok = script_path.is_file() and "_hodei_boards" in script_path.read_text()
    check("completion_install_bash", installed["ok"] and script_ok, {**installed, "script": str(script_path)})

    prefix_files = sorted(
        str(p.relative_to(Path(ns.prefix).resolve()))
        for p in Path(ns.prefix).resolve().rglob("*")
        if p.is_file()
    )
    check(
        "prefix_layout",
        "bin/hodei-boards" in prefix_files
        and any(p.endswith("share/zsh/site-functions/_hodei-boards") for p in prefix_files)
        and any("fish" in p and p.endswith(".fish") for p in prefix_files),
        {"files": prefix_files},
    )

    # Web: serve the embedded client on loopback and fetch it.
    port = free_port()
    server = subprocess.Popen(
        [str(binary), "browser", "--host", "127.0.0.1", "--port", str(port)],
        cwd=str(fixture),
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    web_detail: dict = {"port": port}
    try:
        deadline = time.time() + 20
        index_body = None
        while time.time() < deadline:
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/", timeout=3) as resp:
                    index_body = resp.read().decode("utf-8", "replace")
                break
            except Exception:
                if server.poll() is not None:
                    break
                time.sleep(0.25)
        web_detail["index_ok"] = bool(index_body) and "chunk-" in index_body
        web_detail["external_refs"] = []
        if index_body:
            for token in ("http://", "https://"):
                if token in index_body:
                    web_detail["external_refs"].append(token)
            assets = [t for t in index_body.replace('"', " ").replace("'", " ").split() if "chunk-" in t]
            web_detail["assets_referenced"] = assets[:4]
            fetched = []
            for asset in assets[:2]:
                name = asset.strip("/").split("/")[-1].split("?")[0]
                if not name.startswith("chunk-"):
                    continue
                try:
                    with urllib.request.urlopen(f"http://127.0.0.1:{port}/{name}", timeout=5) as resp:
                        fetched.append({"name": name, "status": resp.status, "bytes": len(resp.read())})
                except Exception as error:  # noqa: BLE001 - recorded as evidence detail
                    fetched.append({"name": name, "error": str(error)})
            web_detail["assets_fetched"] = fetched
    finally:
        server.terminate()
        try:
            server.wait(timeout=5)
        except subprocess.TimeoutExpired:
            server.kill()
    check(
        "web_offline_loopback",
        web_detail.get("index_ok") and not web_detail.get("external_refs"),
        web_detail,
    )

    report = {
        "schema": "hodei-boards/hdb28-install-exercise@1",
        "binary": str(binary),
        "binary_sha256": digest,
        "prefix_files": prefix_files,
        "checks": checks,
        "all_ok": all(c["ok"] for c in checks),
        "note": "Web fetched over 127.0.0.1 only; assets are embedded in the binary (include_bytes).",
    }
    out = Path(ns.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(report, indent=1, ensure_ascii=False) + "\n")
    print(json.dumps({"all_ok": report["all_ok"], "checks": [(c["name"], c["ok"]) for c in checks]}))
    return 0 if report["all_ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
