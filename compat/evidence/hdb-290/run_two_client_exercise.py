#!/usr/bin/env python3
"""Two-client MCP stdio exercise for HDB-290 (KUBE-07).

Reproducible, secret-free. It builds only the `hodei-boards`
package (serially, CARGO_BUILD_JOBS=2) unless --binary is given,
generates one client configuration per project with
`hodei-boards mcp config`, and spawns TWO independent MCP stdio
clients from those generated entries against two homonym projects
(same project_name, different roots, same task id, different
sentinel titles). Each client must initialize, list and re-read
only its own task.

Negatives covered: a nonexistent --cwd is rejected by both the
generator and the server without touching the other project; a
cancellation followed by closing client A leaves client B fully
working; deleting B's generated configuration file preserves B's
project bytes. Every stdout line of both servers must parse as a
JSON-RPC 2.0 frame (logs, if any, belong to stderr).

The MCP client here is a small synthetic JSON-RPC stdio client
declared as such: real third-party clients (Claude, Cursor,
VS Code) are NOT_RUN in this exercise even when their binaries
exist on the host; the receipt records which were detected.

Cargo runs with CARGO_BUILD_JOBS=2 and the receipt records the
exact commands, versions and available memory. No network, no
secret, and the temporary work directory is removed at the end.

Run from a clean tree:
    python3 compat/evidence/hdb-290/run_two_client_exercise.py
Optional:
    python3 compat/evidence/hdb-290/run_two_client_exercise.py --binary /path/to/hodei-boards
"""

import json
import os
import queue
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
RECEIPT_PATH = Path(__file__).resolve().parent / "receipt.json"
COMMANDS = []


def record(command):
    COMMANDS.append(" ".join(str(part) for part in command))


def run(command, cwd=None, env=None, timeout=900):
    record(command)
    proc = subprocess.run(
        [str(part) for part in command],
        cwd=str(cwd) if cwd else None,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    return proc


def clean_env(extra=None):
    env = dict(os.environ)
    env.pop("BACKLOG_CWD", None)
    env.pop("HODEI_BOARDS_WORKSPACE_FILE", None)
    if extra:
        env.update(extra)
    return env


def mem_available():
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemAvailable:"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return "unknown"


def sha256_bytes(data):
    import hashlib

    return hashlib.sha256(data).hexdigest()


def make_project(root, project_name, sentinel_title):
    root = Path(root)
    backlog = root / "backlog"
    for folder in [
        "tasks",
        "drafts",
        "docs",
        "decisions",
        "milestones",
        "archive/tasks",
        "archive/drafts",
        "archive/docs",
        "archive/decisions",
        "archive/milestones",
    ]:
        (backlog / folder).mkdir(parents=True, exist_ok=True)
    (backlog / "config.yml").write_text(
        'project_name: "%s"\n'
        'default_status: "To Do"\n'
        'statuses: ["To Do", "In Progress", "Done"]\n'
        "labels: []\n"
        'date_format: "yyyy-mm-dd"\n'
        'task_prefix: "task"\n'
        "auto_commit: false\n"
        "filesystem_only: true\n" % project_name
    )
    (backlog / "tasks" / ("task-1 - %s.md" % sentinel_title)).write_text(
        "---\n"
        "id: TASK-1\n"
        "title: %s\n"
        "status: To Do\n"
        "assignee: []\n"
        "created_date: '2026-01-01T00:00:00Z'\n"
        "labels: []\n"
        "dependencies: []\n"
        "---\n\nSentinel body for %s.\n" % (sentinel_title, sentinel_title)
    )
    return root


class SyntheticClient:
    """Minimal independent MCP client over stdio (declared synthetic)."""

    def __init__(self, entry, label):
        self.label = label
        self.raw_stdout = []
        self.raw_stderr = []
        self._queue = queue.Queue()
        self._next_id = 1
        # Least-privilege environment: PATH (host tool lookup only,
        # no secret) plus exactly the pinning variables the
        # generated entry declares. Nothing else is inherited.
        env = {}
        if os.environ.get("PATH"):
            env["PATH"] = os.environ["PATH"]
        env.update(entry.get("env") or {})
        record(["<spawn>", entry["command"], *entry.get("args", [])])
        self.proc = subprocess.Popen(
            [entry["command"], *entry.get("args", [])],
            cwd=entry.get("cwd"),
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        threading.Thread(target=self._collect, args=(self.proc.stdout, self.raw_stdout, True), daemon=True).start()
        threading.Thread(target=self._collect, args=(self.proc.stderr, self.raw_stderr, False), daemon=True).start()

    def _collect(self, stream, sink, forward):
        try:
            for line in stream:
                line = line.rstrip("\n")
                sink.append(line)
                if forward:
                    self._queue.put(line)
        except (ValueError, OSError):
            pass

    def send(self, payload):
        self.proc.stdin.write(json.dumps(payload) + "\n")
        self.proc.stdin.flush()

    def request(self, method, params, timeout=30):
        request_id = self._next_id
        self._next_id += 1
        self.send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        deadline = time.time() + timeout
        while True:
            remaining = deadline - time.time()
            if remaining <= 0:
                raise TimeoutError("%s: no response to %s" % (self.label, method))
            line = self._queue.get(timeout=remaining)
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                continue
            if message.get("method") is not None and "id" in message:
                # Server-initiated request (e.g. roots/list).
                self.send({"jsonrpc": "2.0", "id": message["id"], "result": {"roots": []}})
                continue
            if message.get("id") == request_id:
                return message

    def initialize(self):
        result = self.request(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb290-synthetic-client", "version": "1"},
            },
        )
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        return result

    def call_tool(self, name, arguments):
        return self.request("tools/call", {"name": name, "arguments": arguments})

    @staticmethod
    def tool_text(message):
        content = ((message.get("result") or {}).get("content")) or []
        return "\n".join(
            item.get("text", "") for item in content if isinstance(item, dict)
        )

    def stdout_is_protocol_only(self):
        if not self.raw_stdout:
            return False, "no stdout frames"
        for line in self.raw_stdout:
            try:
                parsed = json.loads(line)
            except json.JSONDecodeError:
                return False, "non-JSON stdout line: %r" % line[:120]
            if parsed.get("jsonrpc") != "2.0":
                return False, "frame without jsonrpc 2.0: %r" % line[:120]
        return True, "%d frames" % len(self.raw_stdout)

    def close(self):
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait(timeout=5)

    def kill(self):
        try:
            self.proc.kill()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass


class Checks:
    def __init__(self):
        self.items = []

    def add(self, check_id, ac, passed, detail):
        status = "PASS" if passed else "FAIL"
        detail = " ".join(str(detail).split())[:500]
        self.items.append({"id": check_id, "ac": ac, "status": status, "detail": detail})
        print("HDB290-%s %s (%s) %s" % (status, check_id, ac, detail))
        return passed


def resolve_binary(explicit):
    if explicit:
        path = Path(explicit).resolve()
        if not path.is_file():
            raise SystemExit("binary not found: %s" % path)
        return path
    env = clean_env({"CARGO_BUILD_JOBS": "2"})
    build = run(["cargo", "build", "-p", "hodei-boards", "-j2"], cwd=REPO, env=env, timeout=1800)
    if build.returncode != 0:
        raise SystemExit("cargo build failed:\n%s\n%s" % (build.stdout, build.stderr))
    target_dir = os.environ.get("CARGO_TARGET_DIR")
    if not target_dir:
        meta = run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps"],
            cwd=REPO, env=env, timeout=120,
        )
        if meta.returncode == 0:
            target_dir = json.loads(meta.stdout).get("target_directory")
    if not target_dir:
        target_dir = str(REPO / "target")
    return (Path(target_dir) / "debug" / "hodei-boards").resolve()


def entry_of(document, wrapper, name):
    return document[wrapper][name]


def check_entry(checks, check_id, entry, expected_root, binary):
    problems = []
    command = entry.get("command", "")
    if Path(command) != binary:
        problems.append("command=%s expected=%s" % (command, binary))
    if not Path(command).is_absolute():
        problems.append("command is not absolute")
    if Path(command).name in ("sh", "bash", "zsh"):
        problems.append("command invokes a shell")
    expected_args = ["mcp", "start", "--cwd", str(expected_root)]
    if entry.get("args") != expected_args:
        problems.append("args=%r expected=%r" % (entry.get("args"), expected_args))
    if entry.get("cwd") != str(expected_root):
        problems.append("cwd=%r expected=%r" % (entry.get("cwd"), expected_root))
    expected_env = {"BACKLOG_CWD": str(expected_root)}
    if entry.get("env") != expected_env:
        problems.append("env=%r expected=%r" % (entry.get("env"), expected_env))
    return checks.add(
        check_id,
        "AC1",
        not problems,
        "command=%s args=%s cwd=%s env_keys=%s %s"
        % (command, entry.get("args"), entry.get("cwd"), sorted((entry.get("env") or {}).keys()), "; ".join(problems)),
    )


def main():
    binary_arg = None
    receipt_path = RECEIPT_PATH
    args = sys.argv[1:]
    index = 0
    while index < len(args):
        if args[index] == "--binary" and index + 1 < len(args):
            binary_arg = args[index + 1]
            index += 2
        elif args[index] == "--receipt" and index + 1 < len(args):
            receipt_path = Path(args[index + 1])
            index += 2
        else:
            raise SystemExit("unknown argument: %s" % args[index])

    checks = Checks()
    workdir = Path(tempfile.mkdtemp(prefix="hdb290-exercise-"))
    clients = []
    receipt = {"task": "HDB-290", "workDir": str(workdir), "commands": COMMANDS}
    try:
        binary = resolve_binary(binary_arg)
        version_proc = run([binary, "--version"], cwd=REPO, env=clean_env())
        version_line = (version_proc.stdout or version_proc.stderr).strip().splitlines()[0:1]
        rustc = shutil.which("rustc")
        rustc_line = ""
        if rustc:
            rustc_line = run([rustc, "--version"], cwd=REPO, env=clean_env()).stdout.strip()
        receipt["versions"] = {
            "binaryVersion": version_line[0] if version_line else "unknown",
            "binaryPath": str(binary),
            "builtByExercise": binary_arg is None,
            "rustc": rustc_line or "unknown",
            "python": sys.version.split()[0],
        }
        receipt["host"] = {
            "memAvailable": mem_available(),
            "treeHead": run(["git", "rev-parse", "HEAD"], cwd=REPO, env=clean_env()).stdout.strip(),
        }

        root_a = make_project(workdir / "proj-a", "Same Name", "Alpha sentinel")
        root_b = make_project(workdir / "proj-b", "Same Name", "Beta sentinel")
        root_a_abs = root_a.resolve()
        root_b_abs = root_b.resolve()

        config_a_path = workdir / "client-a-claude.json"
        gen_a = run(
            [binary, "mcp", "config", "--cwd", str(root_a_abs), "--client", "claude", "--output", str(config_a_path)],
            cwd=workdir, env=clean_env(),
        )
        doc_a = json.loads(config_a_path.read_text()) if gen_a.returncode == 0 else {}
        entry_a = entry_of(doc_a, "mcpServers", "hodei-boards") if doc_a else {}
        checks.add(
            "gen_config_a_file_written",
            "AC1",
            gen_a.returncode == 0 and gen_a.stdout.strip() == "" and config_a_path.is_file(),
            "rc=%s stdout_empty=%s stderr=%s" % (gen_a.returncode, gen_a.stdout.strip() == "", gen_a.stderr.strip()[:160]),
        )
        check_entry(checks, "gen_config_a_absolute_pinned", entry_a, root_a_abs, binary)
        receipt["configA"] = doc_a

        config_b_path = workdir / "client-b-vscode.json"
        gen_b = run(
            [binary, "mcp", "config", "--cwd", str(root_b_abs), "--client", "vscode", "--output", str(config_b_path)],
            cwd=workdir, env=clean_env(),
        )
        doc_b = json.loads(config_b_path.read_text()) if gen_b.returncode == 0 else {}
        entry_b = entry_of(doc_b, "servers", "hodei-boards") if doc_b else {}
        checks.add(
            "gen_config_b_vscode_type_stdio",
            "AC1",
            gen_b.returncode == 0 and entry_b.get("type") == "stdio",
            "rc=%s type=%s stderr=%s" % (gen_b.returncode, entry_b.get("type"), gen_b.stderr.strip()[:160]),
        )
        check_entry(checks, "gen_config_b_absolute_pinned", entry_b, root_b_abs, binary)
        receipt["configB"] = doc_b

        client_a = SyntheticClient(entry_a, "A")
        client_b = SyntheticClient(entry_b, "B")
        clients.extend([client_a, client_b])

        init_a = client_a.initialize()
        result_a = init_a.get("result") or {}
        checks.add(
            "client_a_initialize",
            "AC1",
            result_a.get("protocolVersion") == "2025-06-18"
            and (result_a.get("serverInfo") or {}).get("name") == "backlog.md",
            "protocolVersion=%s serverInfo=%s" % (result_a.get("protocolVersion"), result_a.get("serverInfo")),
        )
        receipt["negotiatedA"] = {"protocolVersion": result_a.get("protocolVersion"), "serverInfo": result_a.get("serverInfo")}
        init_b = client_b.initialize()
        result_b = init_b.get("result") or {}
        checks.add(
            "client_b_initialize",
            "AC1",
            result_b.get("protocolVersion") == "2025-06-18"
            and (result_b.get("serverInfo") or {}).get("name") == "backlog.md",
            "protocolVersion=%s serverInfo=%s" % (result_b.get("protocolVersion"), result_b.get("serverInfo")),
        )
        receipt["negotiatedB"] = {"protocolVersion": result_b.get("protocolVersion"), "serverInfo": result_b.get("serverInfo")}

        tools_a = client_a.request("tools/list", {})
        names_a = [tool.get("name") for tool in ((tools_a.get("result") or {}).get("tools") or [])]
        tools_b = client_b.request("tools/list", {})
        names_b = [tool.get("name") for tool in ((tools_b.get("result") or {}).get("tools") or [])]
        checks.add(
            "tools_list_both_clients",
            "AC1",
            "task_list" in names_a and "task_view" in names_a and "task_list" in names_b and "task_view" in names_b,
            "A has task_list/task_view=%s B=%s counts=%s/%s"
            % ("task_list" in names_a and "task_view" in names_a, "task_list" in names_b and "task_view" in names_b, len(names_a), len(names_b)),
        )

        list_a_text = SyntheticClient.tool_text(client_a.call_tool("task_list", {}))
        view_a_text = SyntheticClient.tool_text(client_a.call_tool("task_view", {"id": "TASK-1"}))
        checks.add(
            "client_a_lists_and_rereads_own_task",
            "AC1",
            "Alpha sentinel" in list_a_text and "Alpha sentinel" in view_a_text and "TASK-1" in view_a_text,
            "list_has_alpha=%s view_has_alpha=%s" % ("Alpha sentinel" in list_a_text, "Alpha sentinel" in view_a_text),
        )
        list_b_text = SyntheticClient.tool_text(client_b.call_tool("task_list", {}))
        view_b_text = SyntheticClient.tool_text(client_b.call_tool("task_view", {"id": "TASK-1"}))
        checks.add(
            "client_b_lists_and_rereads_own_task",
            "AC1",
            "Beta sentinel" in list_b_text and "Beta sentinel" in view_b_text and "TASK-1" in view_b_text,
            "list_has_beta=%s view_has_beta=%s" % ("Beta sentinel" in list_b_text, "Beta sentinel" in view_b_text),
        )
        checks.add(
            "homonym_isolation",
            "AC2",
            "Beta sentinel" not in list_a_text
            and "Beta sentinel" not in view_a_text
            and "Alpha sentinel" not in list_b_text
            and "Alpha sentinel" not in view_b_text,
            "both projects share project_name 'Same Name' and task id TASK-1; cross-leak A=%s B=%s"
            % ("Beta sentinel" in list_a_text + view_a_text, "Alpha sentinel" in list_b_text + view_b_text),
        )

        pure_a, detail_a = client_a.stdout_is_protocol_only()
        pure_b, detail_b = client_b.stdout_is_protocol_only()
        checks.add(
            "stdout_protocol_only_both",
            "AC1",
            pure_a and pure_b,
            "A: %s; B: %s; stderr lines A=%s B=%s" % (detail_a, detail_b, len(client_a.raw_stderr), len(client_b.raw_stderr)),
        )

        missing = workdir / "does-not-exist"
        gen_missing = run(
            [binary, "mcp", "config", "--cwd", str(missing)],
            cwd=workdir, env=clean_env(),
        )
        checks.add(
            "nonexistent_cwd_generator_rejected",
            "AC2",
            gen_missing.returncode != 0
            and gen_missing.stdout.strip() == ""
            and "Invalid directory from --cwd" in gen_missing.stderr,
            "rc=%s stdout_empty=%s stderr=%s"
            % (gen_missing.returncode, gen_missing.stdout.strip() == "", gen_missing.stderr.strip()[:200]),
        )
        server_missing = run(
            [binary, "mcp", "start", "--cwd", str(missing)],
            cwd=workdir, env=clean_env(), timeout=30,
        )
        checks.add(
            "nonexistent_cwd_server_rejected",
            "AC2",
            server_missing.returncode != 0
            and server_missing.stdout.strip() == ""
            and "Invalid directory from --cwd" in server_missing.stderr,
            "rc=%s stdout_empty=%s stderr=%s"
            % (server_missing.returncode, server_missing.stdout.strip() == "", server_missing.stderr.strip()[:200]),
        )
        list_b_after = SyntheticClient.tool_text(client_b.call_tool("task_list", {}))
        checks.add(
            "other_project_untouched_after_negatives",
            "AC2",
            "Beta sentinel" in list_b_after,
            "B still lists its task after both rejections: %s" % ("Beta sentinel" in list_b_after),
        )

        client_a.send({"jsonrpc": "2.0", "id": 9000, "method": "tools/call", "params": {"name": "task_list", "arguments": {}}})
        client_a.send(
            {
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": {"requestId": 9000, "reason": "hdb-290 exercise cancellation"},
            }
        )
        list_a_after_cancel = SyntheticClient.tool_text(client_a.call_tool("task_list", {}))
        checks.add(
            "client_a_survives_own_cancellation",
            "AC2",
            "Alpha sentinel" in list_a_after_cancel,
            "A answers a fresh task_list after notifications/cancelled: %s" % ("Alpha sentinel" in list_a_after_cancel),
        )
        client_a.close()
        clients.remove(client_a)
        list_b_final = SyntheticClient.tool_text(client_b.call_tool("task_list", {}))
        view_b_final = SyntheticClient.tool_text(client_b.call_tool("task_view", {"id": "TASK-1"}))
        checks.add(
            "cancel_and_close_a_leave_b_working",
            "AC2",
            "Beta sentinel" in list_b_final and "Beta sentinel" in view_b_final,
            "after A cancelled and closed, B list=%s view=%s"
            % ("Beta sentinel" in list_b_final, "Beta sentinel" in view_b_final),
        )
        client_b.close()
        clients.remove(client_b)

        task_b_path = root_b / "backlog" / "tasks" / "task-1 - Beta sentinel.md"
        proj_config_b = root_b / "backlog" / "config.yml"
        before = {
            "task": sha256_bytes(task_b_path.read_bytes()),
            "config": sha256_bytes(proj_config_b.read_bytes()),
        }
        config_b_path.unlink()
        after = {
            "task": sha256_bytes(task_b_path.read_bytes()),
            "config": sha256_bytes(proj_config_b.read_bytes()),
        }
        checks.add(
            "delete_config_preserves_project_data",
            "AC2",
            not config_b_path.exists() and before == after,
            "config_exists_after_delete=%s hashes_equal=%s" % (config_b_path.exists(), before == after),
        )
        client_b2 = SyntheticClient(entry_b, "B-after-delete")
        clients.append(client_b2)
        client_b2.initialize()
        list_b2 = SyntheticClient.tool_text(client_b2.call_tool("task_list", {}))
        checks.add(
            "project_still_serves_after_config_deletion",
            "AC2",
            "Beta sentinel" in list_b2,
            "fresh spawn from the (deleted file's) entry reads Beta: %s" % ("Beta sentinel" in list_b2),
        )
        client_b2.close()
        clients.remove(client_b2)
    except Exception as error:  # keep the receipt honest on any failure
        checks.add("exercise_completed_without_exception", "AC1", False, "%s: %s" % (type(error).__name__, error))
    finally:
        for client in clients:
            client.kill()
        shutil.rmtree(workdir, ignore_errors=True)

    passed = sum(1 for item in checks.items if item["status"] == "PASS")
    by_ac = {}
    for ac in ("AC1", "AC2"):
        selected = [item for item in checks.items if item["ac"] == ac]
        by_ac[ac] = "PASS" if selected and all(item["status"] == "PASS" for item in selected) else "FAIL"
    receipt["checks"] = checks.items
    receipt["counts"] = {"total": len(checks.items), "passed": passed, "failed": len(checks.items) - passed}
    receipt["verdicts"] = by_ac
    receipt["generatedAt"] = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    detected = {
        name: shutil.which(name)
        for name in ("claude", "cursor", "code")
    }
    receipt["thirdPartyClientsDetected"] = detected
    receipt["notRun"] = [
        "clientes MCP reales de terceros (Claude Code/Desktop, Cursor, VS Code): NOT_RUN; "
        "el ejercicio usa un cliente sintetico JSON-RPC stdio propio declarado. "
        "Detectados en PATH: %s" % detected,
        "windows y macos: sin host; la generacion es agnostica salvo el bit ejecutable unix",
        "workspace scope tools: el generador fija --workspace-file/--workspace-project y "
        "esta cubierto por la suite Rust mcp_client_config, no por este ejercicio de dos proyectos",
    ]
    receipt["commands"] = COMMANDS
    receipt_path.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n")
    print("HDB290 receipt written to %s (%s/%s PASS, verdicts=%s)" % (receipt_path, passed, len(checks.items), by_ac))
    return 0 if passed == len(checks.items) and checks.items else 1


if __name__ == "__main__":
    raise SystemExit(main())


