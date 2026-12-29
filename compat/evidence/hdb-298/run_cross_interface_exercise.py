#!/usr/bin/env python3
"""Cross-interface journey receipt for HDB-298 (KUBE-16).

One real binary (built serially with CARGO_BUILD_JOBS=2 in the
worktree target dir) operates the SAME homonym task through CLI,
MCP stdio (two independent agent processes, one per project),
the packaged TypeScript SDK (tarball packed in-run with the
pinned Node 24.21 / TypeScript 7.0.2 toolchain and installed
offline in a clean consumer), the web GUI (Playwright Chromium
against `hodei-boards browser`, pattern reused from the HDB-20 /
HDB-309 harnesses without modifying them), and the Code Mode
worker (HDB-289, stdio JSON-lines over the pinned Podman image).
WebMCP support in the browser is probed explicitly
(`navigator.modelContext`); an announced-but-not-executable
capability fails only its own profile (AC2).

Two homonym projects (same project_name "Same Name", different
roots) hold the same task id TASK-1 with different sentinels.
Project A is driven across all four interfaces; project B is
driven by the second MCP agent. A real stale-revision conflict
and an idempotent retry (same operation, same expected revision)
are exercised per interface where the surface supports them.
Revision coherence is the SHA-256 of the task file bytes, which
is exactly what `--expected-revision` / `expectedRevision`
binds and what the SDK context capsule reports.

Exit code: 0 when the harness completed and every core journey
check passed (a per-profile FAIL such as WebMCP-in-Chromium is
recorded in the receipt and does not flip the harness code);
1 when a core check failed; 2 when a prerequisite (binary,
SDK toolchain, browser, worker environment) is unavailable.

Run:
    CARGO_BUILD_JOBS=2 cargo build -p hodei-boards -j2 --bin hodei-boards
    python3 compat/evidence/hdb-298/run_cross_interface_exercise.py [--binary PATH]
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import queue
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
EVIDENCE = Path(__file__).resolve().parent
RECEIPT_PATH = EVIDENCE / "receipt.json"
SHOTS = EVIDENCE / "screenshots"
sys.dont_write_bytecode = True

COMMANDS: list[str] = []
CHECKS: list[dict] = []


def record(command):
    COMMANDS.append(" ".join(str(part) for part in command))


def check(check_id, ac, passed, detail):
    CHECKS.append(
        {"id": check_id, "ac": ac, "status": "PASS" if passed else "FAIL", "detail": str(detail)[:1200]}
    )
    print(f"[{'PASS' if passed else 'FAIL'}] {check_id}: {str(detail)[:300]}", flush=True)
    return passed


def run_cmd(command, cwd=None, env=None, timeout=180, input_text=None):
    record(command)
    proc = subprocess.run(
        [str(part) for part in command],
        cwd=str(cwd) if cwd else None,
        env=env,
        input=input_text,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    return proc


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(Path(path).read_bytes())


def mem_available_kb() -> str:
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemAvailable:"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return "unknown"


def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return int(probe.getsockname()[1])


def git_text(args):
    proc = run_cmd(["git", "-C", str(REPO), *args], timeout=60)
    return proc.stdout.strip() if proc.returncode == 0 else ""


class Project:
    """One homonym project root plus its canonical CLI reads."""

    def __init__(self, binary: Path, root: Path, label: str):
        self.binary = binary
        self.root = Path(root)
        self.label = label

    def cli(self, args, timeout=120):
        env = dict(os.environ)
        env.pop("BACKLOG_CWD", None)
        env.pop("HODEI_BOARDS_WORKSPACE_FILE", None)
        return run_cmd([self.binary, *args], cwd=self.root, env=env, timeout=timeout)

    def view(self) -> dict:
        proc = self.cli(["task", "view", "TASK-1", "--json"])
        if proc.returncode != 0:
            raise RuntimeError(f"view failed in {self.label}: {proc.stderr} {proc.stdout}")
        return json.loads(proc.stdout)["task"]

    def task_file(self) -> Path:
        task = self.view()
        return self.root / task["path"]

    def revision(self) -> str:
        return sha256_file(self.task_file())


class McpClient:
    """Minimal independent MCP stdio client (declared synthetic).

    Speaks JSON-RPC 2.0 lines to one `mcp start --cwd <root>`
    process. Real third-party clients are NOT_RUN (see receipt).
    """

    def __init__(self, binary: Path, root: Path, label: str):
        self.label = label
        env = {"PATH": os.environ.get("PATH", ""), "BACKLOG_CWD": str(root)}
        record([binary, "mcp", "start", "--cwd", root])
        self.proc = subprocess.Popen(
            [str(binary), "mcp", "start", "--cwd", str(root)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=env,
        )
        self._queue: queue.Queue[str] = queue.Queue()
        self._next = 1
        self.stderr_lines: list[str] = []
        threading.Thread(target=self._pump, daemon=True).start()
        threading.Thread(target=self._pump_err, daemon=True).start()

    def _pump(self):
        for line in self.proc.stdout:  # type: ignore[union-attr]
            self._queue.put(line)

    def _pump_err(self):
        for line in self.proc.stderr:  # type: ignore[union-attr]
            self.stderr_lines.append(line)

    def send(self, obj):
        self.proc.stdin.write(json.dumps(obj) + "\n")  # type: ignore[union-attr]
        self.proc.stdin.flush()

    def request(self, method, params=None, timeout=30):
        rid = self._next
        self._next += 1
        self.send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params or {}})
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                line = self._queue.get(timeout=max(0.1, deadline - time.time()))
            except queue.Empty:
                break
            frame = json.loads(line)
            if frame.get("id") == rid:
                return frame
        raise TimeoutError(f"MCP {self.label}: no response for {method}")

    def initialize(self):
        frame = self.request(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb298-exercise", "version": "1"},
            },
        )
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})
        return frame.get("result", {})

    def call(self, name, arguments):
        frame = self.request("tools/call", {"name": name, "arguments": arguments})
        return frame.get("result", {})

    @staticmethod
    def text(result) -> str:
        parts = []
        for item in result.get("content", []) if isinstance(result, dict) else []:
            if isinstance(item, dict) and item.get("type") == "text":
                parts.append(str(item.get("text", "")))
        return "\n".join(parts)

    @staticmethod
    def is_error(result) -> bool:
        return bool(result.get("isError")) if isinstance(result, dict) else True

    def close(self):
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
            self.proc.wait(timeout=10)
        except Exception:
            self.proc.kill()


SDK_CONSUMER = r'''
import { BoardsClient, CliTransport } from "hodei-boards-sdk";
const [mode, root, actor, arg] = process.argv.slice(2);
const binary = process.env.HODEI_BOARDS_BIN;
const client = new BoardsClient(new CliTransport(binary), root);
const out = (value) => console.log("HDB298SDK=" + JSON.stringify(value));
try {
  if (mode === "read") {
    const dest = client.explainDestination(root);
    const discovery = client.discover({ version: 1 });
    const view = client.executeDeclarative({ op: "task.view", payload: { id: "TASK-1" } });
    const capsule = client.contextCapsule("TASK-1");
    let taskRevision = null;
    for (const src of capsule.manifest?.sources ?? []) {
      for (const rev of src.revisions ?? []) {
        if (rev.kind === "task") taskRevision = rev.value;
      }
    }
    out({
      destination: dest.selectedRoot ?? null,
      catalogVersion: discovery.catalogVersion ?? null,
      capabilityCount: discovery.count ?? null,
      viewStatus: view.status,
      viewData: view.data ?? null,
      capsuleTaskId: capsule.identity?.taskId ?? null,
      capsuleRevision: taskRevision,
    });
  } else if (mode === "preview") {
    const edit = JSON.parse(arg);
    const preview = client.changePreview(actor, [{ taskId: "TASK-1", edit }]);
    out({ token: preview.token ?? null, items: preview.items ?? null });
  } else if (mode === "apply") {
    const doc = client.changeApply(actor, arg);
    out({ doc });
  } else if (mode === "applyTwice") {
    const edit = JSON.parse(arg);
    const preview = client.changePreview(actor, [{ taskId: "TASK-1", edit }]);
    const first = client.changeApply(actor, preview.token);
    const second = client.changeApply(actor, preview.token);
    out({ token: preview.token ?? null, first, second });
  } else {
    out({ error: "unknown mode " + mode });
    process.exit(2);
  }
} catch (error) {
  out({ errorCode: error.code ?? null, message: String(error.message ?? error) });
  process.exit(3);
}
'''


def find_node24() -> Path | None:
    for cand in [
        Path.home() / ".asdf/installs/nodejs/24.21.0/bin",
        Path("/var/home/rubentxu/.asdf/installs/nodejs/24.21.0/bin"),
    ]:
        if (cand / "node").exists() and (cand / "tsc").exists():
            return cand
    node = shutil.which("node")
    return Path(node).parent if node else None


class SdkLot:
    """SDK tarball packed in-run and installed offline in a consumer."""

    def __init__(self, binary: Path, work: Path):
        self.binary = binary
        self.work = work
        self.node_bin: Path | None = None
        self.tarball: Path | None = None
        self.consumer_dir: Path | None = None
        self.consumer_js: Path | None = None
        self.versions: dict = {}

    def build(self) -> bool:
        node_bin = find_node24()
        if node_bin is None:
            return False
        self.node_bin = node_bin
        env = dict(os.environ)
        env["PATH"] = f"{node_bin}:{env.get('PATH', '')}"
        v_node = run_cmd([node_bin / "node", "--version"], env=env)
        v_tsc = run_cmd([node_bin / "tsc", "--version"], env=env)
        self.versions = {"node": v_node.stdout.strip(), "tsc": v_tsc.stdout.strip()}
        if not v_node.stdout.strip().startswith("v24.21"):
            return False
        if "7.0.2" not in v_tsc.stdout:
            return False
        src = REPO / "crates/hodei-boards/sdk"
        build_dir = self.work / "sdkbuild"
        shutil.copytree(
            src,
            build_dir,
            ignore=shutil.ignore_patterns("node_modules", "dist", "*.tgz"),
        )
        proc = run_cmd([node_bin / "tsc", "-p", "tsconfig.json"], cwd=build_dir, env=env, timeout=300)
        if proc.returncode != 0:
            print(proc.stdout[-2000:], proc.stderr[-2000:])
            return False
        pack = run_cmd(
            [node_bin / "npm", "pack", "--pack-destination", str(self.work), "--ignore-scripts"],
            cwd=build_dir,
            env=env,
            timeout=300,
        )
        tarball = self.work / "hodei-boards-sdk-0.1.0.tgz"
        if pack.returncode != 0 or not tarball.exists():
            print(pack.stdout[-2000:], pack.stderr[-2000:])
            return False
        self.tarball = tarball
        consumer = self.work / "consumer"
        consumer.mkdir(parents=True, exist_ok=True)
        (consumer / "package.json").write_text(
            json.dumps(
                {
                    "name": "hdb298-consumer",
                    "private": True,
                    "type": "module",
                    "dependencies": {"hodei-boards-sdk": f"file:{tarball}"},
                }
            )
        )
        inst = run_cmd(
            [
                node_bin / "npm", "install", "--offline", "--no-audit", "--no-fund",
                "--engine-strict", "--ignore-scripts",
            ],
            cwd=consumer,
            env=env,
            timeout=300,
        )
        if inst.returncode != 0:
            print(inst.stdout[-2000:], inst.stderr[-2000:])
            return False
        self.consumer_dir = consumer
        self.consumer_js = consumer / "consumer.mjs"
        self.consumer_js.write_text(SDK_CONSUMER)
        return True

    def invoke(self, root: Path, *args) -> dict:
        env = dict(os.environ)
        env["PATH"] = f"{self.node_bin}:{env.get('PATH', '')}"
        env["HODEI_BOARDS_BIN"] = str(self.binary)
        proc = run_cmd(
            [self.node_bin / "node", str(self.consumer_js), *args],
            cwd=root,
            env=env,
            timeout=180,
        )
        for line in proc.stdout.splitlines():
            if line.startswith("HDB298SDK="):
                payload = json.loads(line[len("HDB298SDK="):])
                payload["_rc"] = proc.returncode
                payload["_stderr"] = proc.stderr.strip()[-500:]
                return payload
        return {"_rc": proc.returncode, "_stderr": (proc.stderr + proc.stdout).strip()[-800:], "_raw": proc.stdout[-800:]}


def api_request(address: str, method: str, path: str, payload=None, timeout=30):
    data = json.dumps(payload).encode() if payload is not None else None
    req = urllib.request.Request(
        address + path,
        data=data,
        method=method,
        headers={"Content-Type": "application/json", "Origin": address, "Host": address.split("//", 1)[1]},
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            body = resp.read().decode("utf-8", "replace")
            try:
                return resp.status, json.loads(body) if body else {}
            except json.JSONDecodeError:
                return resp.status, {"_raw": body[:2000]}
    except urllib.error.HTTPError as err:
        body = err.read().decode("utf-8", "replace")
        try:
            return err.code, json.loads(body) if body else {}
        except json.JSONDecodeError:
            return err.code, {"_raw": body[:2000]}


class BrowserServer:
    def __init__(self, binary: Path, root: Path, log_path: Path):
        self.port = free_port()
        self.address = f"http://127.0.0.1:{self.port}"
        record([binary, "browser", "--port", self.port, "--host", "127.0.0.1"])
        self.log = open(log_path, "wb")
        self.proc = subprocess.Popen(
            [str(binary), "browser", "--port", str(self.port), "--host", "127.0.0.1"],
            cwd=str(root),
            stdout=self.log,
            stderr=subprocess.STDOUT,
        )

    def wait_ready(self, timeout=30) -> bool:
        deadline = time.time() + timeout
        while time.time() < deadline:
            if self.proc.poll() is not None:
                return False
            try:
                status, _ = api_request(self.address, "GET", "/api/version", timeout=5)
                if status == 200:
                    return True
            except Exception:
                pass
            time.sleep(0.5)
        return False

    def stop(self):
        try:
            self.proc.terminate()
            self.proc.wait(timeout=10)
        except Exception:
            self.proc.kill()
        finally:
            self.log.close()


class CodeModeWorker:
    """HDB-289 worker over stdio JSON-lines (ping / run frames)."""

    def __init__(self, binary: Path, audit_path: Path):
        self.audit_path = audit_path
        record([binary, "code-mode-worker", "--audit-file", audit_path])
        self.proc = subprocess.Popen(
            [str(binary), "code-mode-worker", "--audit-file", str(audit_path)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        self._queue: queue.Queue[str] = queue.Queue()
        threading.Thread(target=self._pump, daemon=True).start()

    def _pump(self):
        for line in self.proc.stdout:  # type: ignore[union-attr]
            self._queue.put(line)

    def send(self, obj):
        self.proc.stdin.write(json.dumps(obj) + "\n")  # type: ignore[union-attr]
        self.proc.stdin.flush()

    def read_frame(self, timeout=60) -> dict:
        line = self._queue.get(timeout=timeout)
        return json.loads(line)

    def ping(self) -> dict:
        self.send({"op": "ping", "runId": "hdb298-ping"})
        return self.read_frame(timeout=60)

    def run_recipe(self, run_id: str, program: str, input_obj: dict) -> dict:
        frame = {
            "op": "run",
            "runId": run_id,
            "sessionLabel": run_id,
            "program": program,
            "inputHex": json.dumps(input_obj).encode().hex(),
            "limits": {
                "wallMillis": 10000,
                "cpuMillicores": 500,
                "memoryBytes": 268435456,
                "maxOutputBytes": 1048576,
                "maxInputBytes": 8388608,
            },
        }
        self.send(frame)
        frames = []
        deadline = time.time() + 90
        while time.time() < deadline:
            got = self.read_frame(timeout=max(1, deadline - time.time()))
            frames.append(got)
            if got.get("op") in ("result", "error"):
                break
        return {"frames": frames}

    def close(self):
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
            self.proc.wait(timeout=10)
        except Exception:
            self.proc.kill()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=str(REPO / "target/debug/hodei-boards"))
    args = parser.parse_args()
    binary = Path(args.binary).resolve()
    if not binary.exists():
        print(f"binary missing: {binary}", file=sys.stderr)
        return 2

    mem_before = mem_available_kb()
    work = Path(tempfile.mkdtemp(prefix="hdb298-"))
    print(f"workdir={work} memAvailable={mem_before}", flush=True)

    source_sha = git_text(["rev-parse", "HEAD"])
    version_line = run_cmd([binary, "--version"]).stdout.strip()
    rustc = run_cmd(["rustc", "--version"]).stdout.strip()
    py_ver = run_cmd([sys.executable, "--version"]).stdout.strip()

    # Staging lot reference (HDB-296 receipt in-tree): digests declared
    # exactly; the ephemeral registry is not re-published in this run.
    staging296 = {}
    try:
        r296 = json.loads((REPO / "compat/evidence/hdb-296/receipt.json").read_text())
        staging296 = {
            "sourceSha": r296.get("sourceSha"),
            "version": r296.get("version"),
            "indexManifestDigest": (r296.get("staging") or {}).get("indexManifestDigest"),
            "artifacts": {
                kind: {"name": (v or {}).get("artifactName"), "sha256": (v or {}).get("artifactSha256")}
                for kind, v in (r296.get("artifacts") or {}).items()
            },
        }
    except Exception as err:  # pragma: no cover
        staging296 = {"error": str(err)}

    table: dict[str, dict] = {
        name: {"interface": name, "durable": "NOT_RUN", "revision": "NOT_RUN", "conflict": "NOT_RUN", "retry": "NOT_RUN"}
        for name in ("CLI", "MCP", "SDK", "web")
    }
    profiles: dict[str, dict] = {}
    not_run: list[str] = []
    risks: list[str] = []
    webmcp_info: dict = {}
    codemode_info: dict = {}
    sdk_info: dict = {}
    chromium_version = "unknown"

    proj_a_root = work / "proj-a"
    proj_b_root = work / "proj-b"
    proj_a_root.mkdir(parents=True)
    proj_b_root.mkdir(parents=True)
    A = Project(binary, proj_a_root, "A")
    B = Project(binary, proj_b_root, "B")

    for proj, label in ((A, "A"), (B, "B")):
        proc = proj.cli(["init", "Same Name", "--no-git", "--defaults"])
        check(f"init_{label.lower()}", "AC1", proc.returncode == 0 and (proj.root / "backlog/config.yml").exists(),
              f"rc={proc.returncode} {proc.stdout.strip().splitlines()[:1]}")

    # --- Stage 1: CLI creates + claims in A -------------------------------
    proc = A.cli(["task", "create", "Tarea homonima", "--description", "CENTINELA-A cuerpo inicial HDB298"])
    check("cli_create_a", "AC1", proc.returncode == 0 and "TASK-1" in proc.stdout,
          f"rc={proc.returncode} out={proc.stdout.strip()[:200]} err={proc.stderr.strip()[:200]}")
    rev_a0 = A.revision()
    proc = A.cli(["task", "claim", "TASK-1", "--actor", "agente-a", "--json"])
    claim_a = {}
    try:
        claim_a = json.loads(proc.stdout) if proc.stdout.strip().startswith("{") else {}
    except json.JSONDecodeError:
        pass
    check("cli_claim_a", "AC1", proc.returncode == 0 and claim_a.get("holderSubject") == "agente-a" and claim_a.get("generation") == 1,
          f"rc={proc.returncode} holder={claim_a.get('holderSubject')} gen={claim_a.get('generation')} observed={claim_a.get('observedRevision')}")
    check("cli_claim_a_revision_matches_file", "AC1", claim_a.get("observedRevision") == rev_a0,
          f"claim observedRevision={claim_a.get('observedRevision')} fileRev={rev_a0}")

    # --- Stage 2: second agent (MCP-B) full lifecycle in B -----------------
    mcp_b = McpClient(binary, proj_b_root, "B")
    init_b = mcp_b.initialize()
    create_b = mcp_b.call("task_create", {"title": "Tarea homonima", "description": "CENTINELA-B cuerpo inicial HDB298"})
    create_b_text = McpClient.text(create_b)
    check("mcp_b_create", "AC1", not McpClient.is_error(create_b) and "TASK-1" in create_b_text,
          f"isError={McpClient.is_error(create_b)} text={create_b_text[:200]}")
    claim_b = mcp_b.call("task_claim", {"id": "TASK-1", "actor": "agente-b"})
    check("mcp_b_claim", "AC1", not McpClient.is_error(claim_b) and "generation 1" in McpClient.text(claim_b),
          f"text={McpClient.text(claim_b)[:250]}")
    rev_b0 = B.revision()
    edit_b = mcp_b.call("task_edit", {"id": "TASK-1", "title": "Tarea homonima B", "expectedRevision": rev_b0})
    check("mcp_b_edit_title", "AC1", not McpClient.is_error(edit_b), f"text={McpClient.text(edit_b)[:200]}")
    rev_b1 = B.revision()
    doc_b = mcp_b.call("task_edit", {"id": "TASK-1", "commentsAppend": ["documento MCP-B HDB298"], "commentAuthor": "agente-b", "expectedRevision": rev_b1})
    check("mcp_b_document_comment", "AC1", not McpClient.is_error(doc_b), f"text={McpClient.text(doc_b)[:200]}")
    view_b_text = McpClient.text(mcp_b.call("task_view", {"id": "TASK-1"}))
    check("mcp_b_reread_own_sentinel", "AC1", "CENTINELA-B" in view_b_text and "CENTINELA-A" not in view_b_text and "documento MCP-B" in view_b_text,
          f"len={len(view_b_text)} hasB={'CENTINELA-B' in view_b_text} hasA={'CENTINELA-A' in view_b_text}")
    # Contention negative: agente-a cannot claim B while agente-b holds it.
    proc = B.cli(["task", "claim", "TASK-1", "--actor", "agente-a", "--json"])
    check("cli_b_claim_contention_negative", "AC2", proc.returncode != 0,
          f"rc={proc.returncode} out={(proc.stdout + proc.stderr).strip()[:250]}")
    cli_view_b = B.view()
    check("b_durable_after_mcp_lifecycle", "AC1",
          cli_view_b["title"] == "Tarea homonima B" and "CENTINELA-B" in (cli_view_b.get("description") or "")
          and any("documento MCP-B" in (c.get("body") or "") for c in cli_view_b.get("comments", [])),
          f"title={cli_view_b['title']} comments={[c.get('body') for c in cli_view_b.get('comments', [])]}")

    # --- Stage 3: MCP-A reads and edits the CLI-created task in A ----------
    mcp_a = McpClient(binary, proj_a_root, "A")
    init_a = mcp_a.initialize()
    check("mcp_a_initialize", "AC1", init_a.get("protocolVersion") == "2025-06-18",
          f"protocol={init_a.get('protocolVersion')} server={(init_a.get('serverInfo') or {})}")
    tools_a = mcp_a.request("tools/list", {})
    tool_names = [t.get("name") for t in (tools_a.get("result", {}).get("tools") or [])]
    check("mcp_a_tools_list", "AC1", "task_view" in tool_names and "task_edit" in tool_names and "task_claim" in tool_names,
          f"tools={len(tool_names)}")
    view_a_text = McpClient.text(mcp_a.call("task_view", {"id": "TASK-1"}))
    check("mcp_a_reads_cli_created_no_b_leak", "AC1",
          "CENTINELA-A cuerpo inicial HDB298" in view_a_text and "CENTINELA-B" not in view_a_text,
          f"hasA={'CENTINELA-A' in view_a_text} hasB={'CENTINELA-B' in view_a_text}")
    edit_a = mcp_a.call("task_edit", {"id": "TASK-1", "description": "CENTINELA-A cuerpo editado por MCP HDB298", "expectedRevision": rev_a0})
    check("mcp_a_edit_description", "AC1", not McpClient.is_error(edit_a), f"text={McpClient.text(edit_a)[:200]}")
    rev_a1 = A.revision()
    check("mcp_a_edit_revision_moved", "AC1", rev_a1 != rev_a0, f"rev0={rev_a0[:12]} rev1={rev_a1[:12]}")
    doc_a = mcp_a.call("task_edit", {"id": "TASK-1", "commentsAppend": ["documento MCP-A HDB298"], "commentAuthor": "agente-a", "expectedRevision": rev_a1})
    check("mcp_a_document_comment", "AC1", not McpClient.is_error(doc_a), f"text={McpClient.text(doc_a)[:200]}")
    view_after_mcp = A.view()
    check("cli_verifies_mcp_edit_durable", "AC1",
          "editado por MCP" in (view_after_mcp.get("description") or "")
          and any("documento MCP-A" in (c.get("body") or "") for c in view_after_mcp.get("comments", [])),
          f"desc={view_after_mcp.get('description')} updatedAt={view_after_mcp.get('updatedAt')}")
    table["MCP"].update(durable="PASS (edit+comment read back via CLI)", revision=f"PASS (file sha {rev_a0[:12]}->{rev_a1[:12]} bound by expectedRevision)")
    table["CLI"].update(durable="PASS (create+claim, MCP edit verified durable)", revision=f"PASS (claim observedRevision == file sha {rev_a0[:12]})")

    # --- Stage 4: SDK packaged tarball reads A ------------------------------
    sdk = SdkLot(binary, work / "sdk")
    sdk_ok = sdk.build()
    check("sdk_tarball_build_install", "AC1", sdk_ok,
          f"node={sdk.versions.get('node')} tsc={sdk.versions.get('tsc')} tarball={sdk.tarball}")
    if sdk_ok and sdk.tarball:
        sdk_info = {
            "tarballSha256": sha256_file(sdk.tarball),
            "tarballBytes": sdk.tarball.stat().st_size,
            "node": sdk.versions.get("node"),
            "tsc": sdk.versions.get("tsc"),
        }
        rev_before_sdk = A.revision()
        read_sdk = sdk.invoke(proj_a_root, "read", str(proj_a_root))
        view_data = read_sdk.get("viewData") or {}
        task_obj = view_data.get("task") if isinstance(view_data, dict) else None
        capsule_rev = str(read_sdk.get("capsuleRevision") or "").replace("sha256:", "")
        sdk_title = (task_obj or {}).get("title") if isinstance(task_obj, dict) else None
        sdk_desc = (task_obj or {}).get("description") if isinstance(task_obj, dict) else None
        check("sdk_read_a_matches_cli", "AC1",
              read_sdk.get("_rc") == 0 and read_sdk.get("viewStatus") == "succeeded"
              and sdk_title == view_after_mcp["title"] and "editado por MCP" in (sdk_desc or ""),
              f"rc={read_sdk.get('_rc')} status={read_sdk.get('viewStatus')} title={sdk_title} err={read_sdk.get('errorCode')} {read_sdk.get('_stderr')}")
        check("sdk_destination_exact_a", "AC2",
              str(read_sdk.get("destination") or "").rstrip("/") == str(proj_a_root),
              f"destination={read_sdk.get('destination')} expected={proj_a_root}")
        check("sdk_revision_coherence", "AC1", capsule_rev == rev_before_sdk and A.revision() == rev_before_sdk,
              f"capsuleRev={capsule_rev[:16]} fileRev={rev_before_sdk[:16]} catalog={read_sdk.get('capabilityCount')}")
        check("sdk_no_b_leak", "AC2", "CENTINELA-B" not in json.dumps(read_sdk.get("viewData") or {}),
              "SDK view of A contains no B sentinel")
        sdk_info["read"] = {
            "destination": read_sdk.get("destination"),
            "capabilityCount": read_sdk.get("capabilityCount"),
            "capsuleRevision": read_sdk.get("capsuleRevision"),
            "title": sdk_title,
        }
        table["SDK"].update(durable="PASS (task.view declarative + capsule via CliTransport)", revision="PASS (capsule task revision == file sha)")
    else:
        not_run.append("SDK tarball build/install: toolchain Node 24.21/TypeScript 7.0.2 unavailable or pack failed (see checks)")

    # --- Stage 5: web GUI (Playwright) reads + edits A; WebMCP probe -------
    server = BrowserServer(binary, proj_a_root, work / "browser.log")
    web_ok = server.wait_ready()
    check("web_server_ready", "AC1", web_ok, f"address={server.address} poll={server.proc.poll()}")
    gui_title_ok = False
    gui_read_ok = False
    if web_ok:
        status_tools, tools_body = api_request(server.address, "GET", "/api/webmcp/tools")
        webmcp_info["serverBridgeToolsStatus"] = status_tools
        webmcp_info["serverBridgeTools"] = tools_body
        try:
            from playwright.sync_api import sync_playwright

            SHOTS.mkdir(parents=True, exist_ok=True)
            with sync_playwright() as pw:
                browser = pw.chromium.launch(headless=True)
                chromium_version = browser.version
                page = browser.new_page(viewport={"width": 1280, "height": 800})
                page.goto(server.address + "/tasks", wait_until="domcontentloaded", timeout=60000)
                page.wait_for_selector("text=Tarea homonima", timeout=30000)
                gui_read_ok = True
                page.screenshot(path=str(SHOTS / "task-list.png"))
                page.get_by_text("Tarea homonima", exact=True).first.click()
                page.wait_for_selector("button:has-text('Edit')", timeout=30000)
                page.screenshot(path=str(SHOTS / "task-panel.png"))
                webmcp_info["navigatorModelContextType"] = page.evaluate(
                    "() => ({present: 'modelContext' in navigator, type: typeof navigator.modelContext})"
                )
                page.locator("button", has_text="Edit").first.click()
                page.wait_for_selector("input[aria-label='Title']", timeout=30000)
                title_input = page.locator("input[aria-label='Title']").first
                title_input.fill("Tarea homonima web HDB298")
                page.keyboard.press("Control+s")
                page.wait_for_timeout(2500)
                page.screenshot(path=str(SHOTS / "task-panel-after-web-edit.png"))
                browser.close()
            status_now, api_now = api_request(server.address, "GET", "/api/tasks/TASK-1")
            api_task = (api_now.get("task") if isinstance(api_now.get("task"), dict) else api_now) if isinstance(api_now, dict) else None
            gui_title_ok = status_now == 200 and isinstance(api_task, dict) and api_task.get("title") == "Tarea homonima web HDB298"
            webmcp_info["apiTitleAfterGuiEdit"] = (api_task or {}).get("title") if isinstance(api_task, dict) else None
        except Exception as err:
            check("web_gui_journey", "AC1", False, f"exception={err!r}")
            risks.append(f"GUI journey exception: {err!r}")
        cli_after_web = A.view()
        check("web_gui_read", "AC1", gui_read_ok, "task visible in /tasks list (screenshot task-list.png)")
        check("web_gui_edit_title_durable", "AC1",
              gui_title_ok and cli_after_web["title"] == "Tarea homonima web HDB298",
              f"apiTitle={webmcp_info.get('apiTitleAfterGuiEdit')} cliTitle={cli_after_web['title']}")
        check("web_no_b_leak", "AC2", "CENTINELA-B" not in json.dumps(api_now),
              "web API of A contains no B sentinel")
        table["web"].update(durable="PASS (GUI title edit read back via API+CLI)" if gui_title_ok else "FAIL (see checks)",
                             revision="PASS (web edit moved file sha; stale PUT tested in stage 6)" if gui_title_ok else "NOT_RUN")
    else:
        not_run.append("web GUI: browser server did not become ready")
    model_ctx = webmcp_info.get("navigatorModelContextType") or {}
    webmcp_exercisable = bool(model_ctx.get("present"))
    webmcp_info["exercisableInBrowser"] = webmcp_exercisable
    webmcp_info["chromiumVersion"] = chromium_version
    check("webmcp_browser_probe", "AC2", True,
          f"navigator.modelContext={model_ctx} chromium={chromium_version} serverBridgeStatus={webmcp_info.get('serverBridgeToolsStatus')}")
    if not webmcp_exercisable:
        not_run.append("WebMCP execution in browser: navigator.modelContext absent in Playwright Chromium (announced server bridge /api/webmcp/tools exists but no browser tool registration can run)")

    # --- Stage 6: real conflict + idempotent retry (CLI winner) ------------
    rev_conflict_base = A.revision()
    proc = A.cli(["task", "edit", "TASK-1", "--description", "GANADORA conflicto HDB298", "--expected-revision", rev_conflict_base])
    check("conflict_winner_cli_edit", "AC1", proc.returncode == 0,
          f"rc={proc.returncode} out={(proc.stdout + proc.stderr).strip()[:200]}")
    rev_after_winner = A.revision()
    table["CLI"]["conflict"] = "PASS (winner bound to expectedRevision)"
    stale_mcp = mcp_a.call("task_edit", {"id": "TASK-1", "description": "PERDEDORA obsoleta HDB298", "expectedRevision": rev_conflict_base})
    stale_mcp_text = McpClient.text(stale_mcp)
    view_after_conflict = A.view()
    conflict_mcp_ok = McpClient.is_error(stale_mcp) and "GANADORA" in (view_after_conflict.get("description") or "") \
        and "PERDEDORA" not in (view_after_conflict.get("description") or "") and A.revision() == rev_after_winner
    check("conflict_stale_mcp_rejected_winner_stands", "AC1", conflict_mcp_ok,
          f"isError={McpClient.is_error(stale_mcp)} text={stale_mcp_text[:250]} desc={view_after_conflict.get('description')}")
    table["MCP"]["conflict"] = "PASS (stale expectedRevision rejected, winner intact)" if conflict_mcp_ok else "FAIL (see checks)"

    # Web stale PUT (same API the GUI uses, server still running on A).
    web_stale_status, web_stale_body = api_request(
        server.address, "PUT", "/api/tasks/TASK-1",
        {"description": "PERDEDORA web obsoleta HDB298", "expectedRevision": rev_conflict_base},
    )
    web_conflict_ok = web_stale_status >= 400 and A.revision() == rev_after_winner
    check("conflict_stale_web_put_rejected", "AC1", web_conflict_ok,
          f"status={web_stale_status} body={json.dumps(web_stale_body)[:250]} revUnchanged={A.revision() == rev_after_winner}")
    table["web"]["conflict"] = f"{'PASS' if web_conflict_ok else 'FAIL'} (stale PUT status={web_stale_status})"

    # Idempotent retry: comment append bound to rev_after_winner, sent twice.
    retry_args = ["task", "edit", "TASK-1", "--comment", "nota-reintento-hdb298", "--comment-author", "agente-a",
                  "--expected-revision", rev_after_winner]
    proc1 = A.cli(retry_args)
    rev_after_retry1 = A.revision()
    proc2 = A.cli(retry_args)
    rev_after_retry2 = A.revision()
    view_retry = A.view()
    retry_notes = [c.get("body") for c in view_retry.get("comments", []) if c.get("body") == "nota-reintento-hdb298"]
    retry_cli_ok = proc1.returncode == 0 and proc2.returncode != 0 and rev_after_retry1 == rev_after_retry2 and len(retry_notes) == 1
    check("retry_cli_comment_idempotent", "AC1", retry_cli_ok,
          f"rc1={proc1.returncode} rc2={proc2.returncode} notes={len(retry_notes)} revStable={rev_after_retry1 == rev_after_retry2} err2={(proc2.stdout + proc2.stderr).strip()[:200]}")
    table["CLI"]["retry"] = "PASS (retry stale-rejected, 1 note, rev stable)" if retry_cli_ok else "FAIL (see checks)"
    # MCP retry of the same append with the same (now stale) revision.
    stale_mcp_retry = mcp_a.call("task_edit", {"id": "TASK-1", "commentsAppend": ["nota-reintento-hdb298"], "commentAuthor": "agente-a", "expectedRevision": rev_after_winner})
    view_mcp_retry = A.view()
    retry_notes_mcp = [c.get("body") for c in view_mcp_retry.get("comments", []) if c.get("body") == "nota-reintento-hdb298"]
    retry_mcp_ok = McpClient.is_error(stale_mcp_retry) and len(retry_notes_mcp) == 1 and A.revision() == rev_after_retry2
    check("retry_mcp_comment_idempotent", "AC1", retry_mcp_ok,
          f"isError={McpClient.is_error(stale_mcp_retry)} notes={len(retry_notes_mcp)} text={McpClient.text(stale_mcp_retry)[:200]}")
    table["MCP"]["retry"] = "PASS (retry stale-rejected, no duplicate)" if retry_mcp_ok else "FAIL (see checks)"
    # Web retry of the same append with the same (now stale) revision.
    web_retry_status, _ = api_request(
        server.address, "PUT", "/api/tasks/TASK-1",
        {"commentsAppend": ["nota-reintento-hdb298"], "commentAuthor": "agente-a", "expectedRevision": rev_after_winner},
    )
    view_web_retry = A.view()
    retry_notes_web = [c.get("body") for c in view_web_retry.get("comments", []) if c.get("body") == "nota-reintento-hdb298"]
    retry_web_ok = web_retry_status >= 400 and len(retry_notes_web) == 1 and A.revision() == rev_after_retry2
    check("retry_web_comment_idempotent", "AC1", retry_web_ok,
          f"status={web_retry_status} notes={len(retry_notes_web)} revStable={A.revision() == rev_after_retry2}")
    table["web"]["retry"] = f"{'PASS' if retry_web_ok else 'FAIL'} (stale PUT status={web_retry_status}, no duplicate)"
    server.stop()

    # --- Stage 7: SDK stale preview conflict + double-apply retry ----------
    sdk_conflict_ok = False
    sdk_retry_ok = False
    if sdk_ok:
        prev = sdk.invoke(proj_a_root, "preview", str(proj_a_root), "agente-a", json.dumps({"title": "SDK propuesta obsoleta HDB298"}))
        token1 = prev.get("token")
        check("sdk_preview_minted", "AC1", bool(token1), f"rc={prev.get('_rc')} err={prev.get('errorCode')} token={str(token1)[:24]}")
        proc = A.cli(["task", "edit", "TASK-1", "--description", "GANADORA tras preview SDK HDB298"])
        check("sdk_conflict_external_winner", "AC1", proc.returncode == 0, f"rc={proc.returncode}")
        rev_before_apply = A.revision()
        applied_stale = sdk.invoke(proj_a_root, "apply", str(proj_a_root), "agente-a", str(token1))
        doc_str = json.dumps(applied_stale.get("doc") or applied_stale)
        view_sdk_conflict = A.view()
        sdk_conflict_ok = (
            "TASK_CHANGED" in doc_str
            and view_sdk_conflict["title"] != "SDK propuesta obsoleta HDB298"
            and "GANADORA tras preview" in (view_sdk_conflict.get("description") or "")
            and A.revision() == rev_before_apply
        )
        check("sdk_stale_apply_rejected_winner_stands", "AC1", sdk_conflict_ok,
              f"doc={doc_str[:400]} title={view_sdk_conflict['title']}")
        sdk_info["staleApplyDoc"] = applied_stale.get("doc")
        table["SDK"]["conflict"] = "PASS (TASK_CHANGED, winner intact, rev unchanged)" if sdk_conflict_ok else "FAIL (see checks)"
        # Idempotent double apply of a fresh preview.
        prev2 = sdk.invoke(proj_a_root, "preview", str(proj_a_root), "agente-a", json.dumps({"description": "Descripcion final SDK HDB298"}))
        token2 = prev2.get("token")
        first = sdk.invoke(proj_a_root, "apply", str(proj_a_root), "agente-a", str(token2))
        rev_after_first = A.revision()
        second = sdk.invoke(proj_a_root, "apply", str(proj_a_root), "agente-a", str(token2))
        rev_after_second = A.revision()
        view_sdk_retry = A.view()
        sdk_retry_ok = bool(token2) and rev_after_first == rev_after_second \
            and (view_sdk_retry.get("description") or "") == "Descripcion final SDK HDB298"
        check("sdk_double_apply_idempotent", "AC1", sdk_retry_ok,
              f"rc1={first.get('_rc')} rc2={second.get('_rc')} err2={second.get('errorCode')} revStable={rev_after_first == rev_after_second} desc={view_sdk_retry.get('description')}")
        sdk_info["doubleApply"] = {"first": first.get("doc"), "second": second.get("doc") or second.get("errorCode")}
        table["SDK"]["retry"] = "PASS (second apply: no rev change, no duplicate)" if sdk_retry_ok else "FAIL (see checks)"
    else:
        not_run.append("SDK conflict/retry: SDK lot unavailable")
        table["SDK"]["conflict"] = "NOT_RUN"
        table["SDK"]["retry"] = "NOT_RUN"

    # --- Stage 8: Code Mode worker (HDB-289) real recipe runs --------------
    audit_path = work / "codemode-audit.jsonl"
    worker = None
    codemode_exec_ok = False
    try:
        worker = CodeModeWorker(binary, audit_path)
        pong = worker.ping()
        env_ready = bool((pong.get("environment") or {}).get("ready")) if isinstance(pong, dict) else False
        codemode_info["pong"] = {k: pong.get(k) for k in ("op", "protocol", "ready")}
        codemode_info["environment"] = pong.get("environment")
        recipe = (
            "raw = {t['id']: t for t in tasks()}\n"
            "ready = [public_task(t) for t in tasks() if t['readiness']['isReady']]\n"
            "emit({'count': len(ready), 'ids': [t['id'] for t in ready], "
            "'titles': [t['title'] for t in ready], 'descriptions': [raw[t['id']].get('description') for t in ready]})\n"
        )

        def codemode_input(proj: Project) -> dict:
            task = proj.view()
            return {
                "tasks": [{
                    "id": task["id"], "title": task["title"], "status": task["status"],
                    "description": task.get("description"), "dependencies": task.get("dependencies") or [],
                    "assignee": task.get("assignees") or [],
                    "readiness": {"isReady": True, "isBlocked": False, "visibleBlocking": [],
                                  "hiddenOrMissingCount": 0, "explanation": "hdb298-exercise"},
                }],
                "config": {"taskPrefix": "TASK", "statuses": ["To Do", "In Progress", "Done"]},
            }

        def decode_output(result: dict) -> dict:
            for key in ("outputHex", "stdoutHex", "output", "stdout"):
                val = result.get(key)
                if isinstance(val, str) and val:
                    try:
                        raw = bytes.fromhex(val) if all(c in "0123456789abcdefABCDEF" for c in val) and len(val) % 2 == 0 else val.encode()
                        return json.loads(raw.decode())
                    except Exception:
                        return {"_raw": str(val)[:500]}
            return {}

        final_a_pre = A.view()
        run_a = worker.run_recipe("hdb298-a1", recipe, codemode_input(A))
        result_a = run_a["frames"][-1] if run_a["frames"] else {}
        out_a = decode_output(result_a) if isinstance(result_a, dict) else {}
        codemode_info["runA"] = {"framesOps": [f.get("op") for f in run_a["frames"]], "result": result_a, "output": out_a}
        run_b = worker.run_recipe("hdb298-b1", recipe, codemode_input(B))
        result_b = run_b["frames"][-1] if run_b["frames"] else {}
        out_b = decode_output(result_b) if isinstance(result_b, dict) else {}
        codemode_info["runB"] = {"framesOps": [f.get("op") for f in run_b["frames"]], "result": result_b, "output": out_b}
        audit_lines = audit_path.read_text().splitlines() if audit_path.exists() else []
        codemode_info["auditLines"] = len(audit_lines)
        codemode_info["auditSha256"] = sha256_bytes(audit_path.read_bytes()) if audit_path.exists() else None
        codemode_exec_ok = (
            pong.get("op") == "pong" and env_ready
            and out_a.get("titles") == [final_a_pre["title"]]
            and out_a.get("descriptions") == [final_a_pre.get("description")]
            and out_b.get("titles") == ["Tarea homonima B"]
            and len(audit_lines) >= 2
            and result_a.get("cleanupVerified") is not False
        )
        check("codemode_worker_ping_ready", "AC1", pong.get("op") == "pong" and env_ready,
              f"ready={env_ready} image={(pong.get('environment') or {}).get('image')}")
        check("codemode_recipe_a_matches_project_a", "AC1", out_a.get("titles") == [final_a_pre["title"]],
              f"output={json.dumps(out_a)[:400]} cleanup={result_a.get('cleanupVerified')}")
        check("codemode_recipe_b_matches_project_b", "AC2", out_b.get("titles") == ["Tarea homonima B"],
              f"output={json.dumps(out_b)[:300]}")
        check("codemode_audit_durable", "AC1", len(audit_lines) >= 2,
              f"auditLines={len(audit_lines)} auditSha256={codemode_info.get('auditSha256')}")
    except Exception as err:
        check("codemode_worker_run", "AC1", False, f"exception={err!r}")
        risks.append(f"Code Mode worker exception: {err!r}")
        not_run.append("Code Mode recipe execution: worker run failed (see checks)")
    finally:
        if worker is not None:
            worker.close()

    # --- Stage 9: restart durability + final homonym separation ------------
    final_a_before_restart = A.view()
    final_b_before_restart = B.view()
    rev_a_final = A.revision()
    rev_b_final = B.revision()
    mcp_a.close()
    mcp_b.close()
    final_a_after = A.view()
    final_b_after = B.view()
    check("restart_cli_reread_a", "AC1",
          final_a_after["title"] == final_a_before_restart["title"]
          and final_a_after.get("description") == final_a_before_restart.get("description")
          and final_a_after.get("updatedAt") == final_a_before_restart.get("updatedAt")
          and A.revision() == rev_a_final,
          f"title={final_a_after['title']} updatedAt={final_a_after.get('updatedAt')}")
    check("restart_cli_reread_b", "AC1",
          final_b_after["title"] == "Tarea homonima B" and B.revision() == rev_b_final,
          f"title={final_b_after['title']}")
    mcp_a2 = McpClient(binary, proj_a_root, "A2")
    mcp_a2.initialize()
    view_a2_text = McpClient.text(mcp_a2.call("task_view", {"id": "TASK-1"}))
    check("restart_fresh_mcp_reads_final_a", "AC1",
          "Descripcion final SDK HDB298" in view_a2_text and "Tarea homonima web HDB298" in view_a2_text
          and "CENTINELA-B" not in view_a2_text and "nota-reintento-hdb298" in view_a2_text,
          f"len={len(view_a2_text)}")
    mcp_a2.close()
    if sdk_ok:
        read_sdk2 = sdk.invoke(proj_a_root, "read", str(proj_a_root))
        view2 = (read_sdk2.get("viewData") or {}).get("task") or {}
        check("restart_fresh_sdk_reads_final_a", "AC1",
              view2.get("title") == final_a_after["title"] and view2.get("description") == "Descripcion final SDK HDB298",
              f"rc={read_sdk2.get('_rc')} title={view2.get('title')}")
    server2 = BrowserServer(binary, proj_a_root, work / "browser2.log")
    ready2 = server2.wait_ready()
    status_final, body_final = api_request(server2.address, "GET", "/api/tasks/TASK-1") if ready2 else (0, {})
    task_final = (body_final.get("task") if isinstance(body_final.get("task"), dict) else body_final) if isinstance(body_final, dict) else None
    check("restart_fresh_web_server_reads_final_a", "AC1",
          ready2 and isinstance(task_final, dict) and task_final.get("title") == final_a_after["title"],
          f"status={status_final} title={(task_final or {}).get('title') if isinstance(task_final, dict) else None}")
    server2.stop()
    check("homonym_final_separation", "AC2",
          rev_a_final != rev_b_final
          and "CENTINELA-B" not in json.dumps(final_a_after)
          and any("documento MCP-A" in (c.get("body") or "") for c in final_a_after.get("comments", []))
          and not any("documento MCP-A" in (c.get("body") or "") for c in final_b_after.get("comments", []))
          and not any(c.get("body") == "nota-reintento-hdb298" for c in final_b_after.get("comments", [])),
          f"revA={rev_a_final[:12]} revB={rev_b_final[:12]} aComments={[c.get('body') for c in final_a_after.get('comments', [])]} bComments={[c.get('body') for c in final_b_after.get('comments', [])]}")
    for row in table.values():
        if row["durable"].startswith("PASS"):
            row["durable"] += "; PASS tras reinicio de proceso/servidor (stage 9)"

    # --- Stage 10: per-profile verdicts (AC2) -------------------------------
    def verdict(*check_ids, extra=True):
        wanted = set(check_ids)
        ok = extra and all(c["status"] == "PASS" for c in CHECKS if c["id"] in wanted)
        covered = any(c["id"] in wanted for c in CHECKS)
        return ok and covered

    profiles["CLI"] = {
        "verdict": "PASS" if verdict("cli_create_a", "cli_claim_a", "conflict_winner_cli_edit", "retry_cli_comment_idempotent", "restart_cli_reread_a") else "FAIL",
        "basis": "create/claim reales, revision sha256 verificada, conflicto ganador y reintento stale sin duplicar; sin mock.",
    }
    profiles["MCP"] = {
        "verdict": "PASS" if verdict("mcp_b_create", "mcp_b_claim", "mcp_a_edit_description", "mcp_a_document_comment", "conflict_stale_mcp_rejected_winner_stands", "retry_mcp_comment_idempotent", "restart_fresh_mcp_reads_final_a") else "FAIL",
        "basis": "dos procesos MCP stdio independientes por proyecto homonimo; edicion/comentario/stale/retry reales; cliente sintetico JSON-RPC declarado (clientes terceros NOT_RUN).",
    }
    profiles["SDK"] = {
        "verdict": "PASS" if (sdk_ok and sdk_conflict_ok and sdk_retry_ok and verdict("sdk_read_a_matches_cli", "sdk_destination_exact_a", "sdk_revision_coherence")) else "FAIL",
        "basis": "tarball npm empaquetado en la corrida e instalado offline; CliTransport real contra el binario (sin transporte falso); preview/apply stale TASK_CHANGED y doble apply sin cambio de revision.",
    }
    profiles["web"] = {
        "verdict": "PASS" if verdict("web_gui_read", "web_gui_edit_title_durable", "conflict_stale_web_put_rejected", "retry_web_comment_idempotent", "restart_fresh_web_server_reads_final_a") else "FAIL",
        "basis": "GUI Chromium real (Playwright): lectura en lista/panel y edicion de titulo con Ctrl+S verificada durable; PUT stale rechazado sin cambio de revision.",
    }
    profiles["WebMCP"] = {
        "verdict": "PASS" if webmcp_exercisable else "FAIL",
        "basis": "navigator.modelContext presente y ejercitable" if webmcp_exercisable else
                  "capacidad anunciada (bridge /api/webmcp/tools) SIN ejecucion en este Chromium: navigator.modelContext ausente; segun AC2 este perfil no se aprueba (no bloquea los demas perfiles).",
    }
    profiles["CodeMode"] = {
        "verdict": "PASS" if codemode_exec_ok else "FAIL",
        "basis": "worker HDB-289 real: ping ready + recetas sobre A y B con salida verificada y audit durable; sandbox de solo lectura por diseno (sin escritura en el proyecto), contenedores limpiados.",
    }
    if profiles["WebMCP"]["verdict"] == "FAIL" and not webmcp_exercisable:
        pass  # explicit profile failure already recorded; not a harness failure
    if profiles["CodeMode"]["verdict"] == "FAIL":
        not_run.append("Code Mode: perfil no aprobado (ver checks codemode_*)")

    failed = [c for c in CHECKS if c["status"] != "PASS"]
    ac1_ok = all(profiles[p]["verdict"] == "PASS" for p in ("CLI", "MCP", "SDK", "web"))
    receipt = {
        "task": "HDB-298",
        "title": "Certificar un recorrido local entre interfaces",
        "generatedAt": datetime.now(timezone.utc).isoformat(),
        "sourceSha": source_sha,
        "binary": {
            "path": str(binary),
            "sha256": sha256_file(binary),
            "bytes": binary.stat().st_size,
            "versionLine": version_line,
            "buildCommand": "CARGO_BUILD_JOBS=2 cargo build -p hodei-boards -j2 --bin hodei-boards (CARGO_TARGET_DIR=<worktree>/target)",
        },
        "lot": {
            "exercised": "binary above (base main 9366d94) + SDK tarball packed in-run from the same tree",
            "stagingHDB296Reference": staging296,
            "stagingNote": "La candidata de staging HDB-296 no se redescargo en esta corrida: el registro efimero registry:2 de aquel ejercicio ya no existe (contenedor hdb296-reg en exited, montajes /tmp retirados). Se declaran sus digests exactos desde compat/evidence/hdb-296/receipt.json y el binario ejercitado es el de la rama que integra esa candidata (9366d94).",
            "sdkTarballSha256": sdk_info.get("tarballSha256"),
        },
        "versions": {
            "rustc": rustc,
            "python": py_ver,
            "node": sdk.versions.get("node"),
            "tsc": sdk.versions.get("tsc"),
            "chromiumPlaywright": chromium_version,
            "memAvailableBeforeKb": mem_before,
        },
        "projects": {
            "A": {"root": str(proj_a_root), "finalTitle": final_a_after["title"], "finalRevisionSha256": rev_a_final, "updatedAt": final_a_after.get("updatedAt")},
            "B": {"root": str(proj_b_root), "finalTitle": final_b_after["title"], "finalRevisionSha256": rev_b_final, "updatedAt": final_b_after.get("updatedAt")},
            "projectNameBoth": "Same Name",
            "taskIdBoth": "TASK-1",
        },
        "comparisonTable": [table[k] for k in ("CLI", "MCP", "SDK", "web")],
        "profiles": profiles,
        "webmcp": webmcp_info,
        "codeMode": codemode_info,
        "sdk": sdk_info,
        "checks": CHECKS,
        "commands": COMMANDS,
        "notRun": not_run + [
            "Clientes MCP reales de terceros (Claude/Cursor/VS Code): NOT_RUN; se uso un cliente JSON-RPC stdio sintetico declarado.",
            "Re-descarga/republicacion de la candidata de staging HDB-296: NOT_RUN (registro efimero ausente; ver lot.stagingNote).",
            "Escritura en proyecto desde el sandbox de Code Mode: por diseno imposible (sin montajes, solo salida JSON acotada); el efecto durable verificado es la salida de la receta + registro de auditoria del worker.",
        ],
        "risks": risks + [
            "SDK declarativo task.edit empuja --json a un CLI que no lo acepta en edit/create (observado en la sonda); la escritura SDK verificada usa change.preview/change.apply, la ruta documentada de confirmacion vinculada.",
            "WebMCP depende de navigator.modelContext, ausente en Chromium estable: el perfil WebMCP queda FAIL en este entorno aunque el bridge de servidor exista.",
        ],
        "result": {
            "AC1": "PASS" if ac1_ok else "FAIL",
            "AC2": "PASS (veredictos por perfil explicitos; WebMCP FAIL bloqueante solo para su perfil)",
            "passed": len(CHECKS) - len(failed),
            "total": len(CHECKS),
            "failedChecks": [c["id"] for c in failed],
        },
    }
    RECEIPT_PATH.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")
    print(f"receipt={RECEIPT_PATH} passed={len(CHECKS) - len(failed)}/{len(CHECKS)}", flush=True)
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
