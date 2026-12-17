#!/usr/bin/env python3
"""HDB-16 receipt: the local API of Hodei Boards against the pinned oracle.

The runner compares the full JSON body, status and Content-Type of every
project operation route of the candidate against the oracle server over a
populated fixture, runs the audited cases of the local surface (host guard,
project-file boundary including symbolic links, WebSocket single-event
delivery, create-lock containment and stale recovery, conflict on a stale
revision) and records the identity of the workspace, the candidate and the
oracle.

Usage:
    python3 -B compat/runner/hdb16_receipt.py --candidate-bin <binary>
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
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
WORKSPACE = REPO.parent
ORACLE_NAME = "backlog-oracle-236629be"

sys.path.insert(0, str(Path(__file__).resolve().parent))

from hdb16_fixture import RECORDED_FIXTURE_MTIME_ISO, copy_fixture  # noqa: E402


def find_oracle() -> Path | None:
    """Locates the pinned oracle binary from the repository or its workspace."""
    for parent in [REPO, *REPO.parents]:
        candidate = parent / "lab" / "oracle-bin" / ORACLE_NAME
        if candidate.exists():
            return candidate
    return None


ORACLE = find_oracle()
FIXTURE = REPO / "compat" / "fixtures" / "hdb16-populated"

# Project operation routes compared body-for-body against the oracle.
DIFFERENTIAL_CASES: list[tuple[str, str, str | None]] = [
    ("GET", "/api/version", None),
    ("GET", "/api/workspace", None),
    ("GET", "/api/statuses", None),
    ("GET", "/api/status", None),
    ("GET", "/api/config", None),
    ("GET", "/api/tasks", None),
    ("GET", "/api/tasks?status=To%20Do", None),
    ("GET", "/api/tasks?priority=High", None),
    ("GET", "/api/tasks?label=backend", None),
    ("GET", "/api/tasks?excludeStatus=Done", None),
    ("GET", "/api/tasks?assignee=ana", None),
    ("GET", "/api/tasks/task-1", None),
    ("GET", "/api/tasks/task-2", None),
    ("GET", "/api/tasks/task-10", None),
    ("GET", "/api/tasks/task-12", None),
    ("GET", "/api/tasks/task-3", None),
    ("GET", "/api/tasks/task-404", None),
    ("GET", "/api/task/task-1", None),
    ("GET", "/api/drafts", None),
    ("GET", "/api/drafts/draft-1", None),
    ("GET", "/api/docs", None),
    ("GET", "/api/doc/doc-1", None),
    ("GET", "/api/doc/missing", None),
    ("GET", "/api/document-files?path=Plain%20Note.md", None),
    ("GET", "/api/document-files?path=../config.yml", None),
    ("GET", "/api/document-files?path=", None),
    ("GET", "/api/document-files?path=missing.md", None),
    ("GET", "/api/document-files?path=doc-1%20-%20Architecture.md", None),
    ("GET", "/api/decisions", None),
    ("GET", "/api/decision/decision-1", None),
    ("GET", "/api/decision/decision-2", None),
    ("GET", "/api/decision/missing", None),
    ("GET", "/api/decision-statuses", None),
    ("GET", "/api/milestones", None),
    ("GET", "/api/milestones/archived", None),
    ("GET", "/api/milestones/m-0", None),
    ("GET", "/api/milestones/m-1", None),
    ("GET", "/api/milestones/missing", None),
    ("GET", "/api/statistics", None),
    ("GET", "/api/search?query=alpha", None),
    ("GET", "/api/search?query=store", None),
    ("GET", "/api/search?query=beta", None),
    ("GET", "/api/search", None),
    ("GET", "/api/search?limit=2", None),
    ("GET", "/api/search?type=task&query=alpha", None),
    ("GET", "/api/search?type=document&query=search", None),
    ("GET", "/api/search?type=decision&query=fuse", None),
    ("GET", "/api/search?query=zzzmissing", None),
    ("GET", "/api/search?limit=0", None),
    ("GET", "/api/search?type=bad", None),
    ("GET", "/api/project-file?path=backlog/config.yml", None),
    ("GET", "/api/project-file?path=../outside.txt", None),
    ("GET", "/api/project-file?path=/etc/passwd", None),
    ("GET", "/api/project-file?path=backlog/../backlog/config.yml", None),
    ("GET", "/api/project-file?path=backlog/tasks", None),
    ("GET", "/api/project-file?path=", None),
    ("GET", "/nope", None),
    ("GET", "/", None),
    ("GET", "/tasks", None),
    ("GET", "/chunk-x36h4g4n.js", None),
    ("GET", "/chunk-t03whq8k.css", None),
    ("GET", "/favicon-nj6r3f8v.png", None),
]

# Routes owned by the repair surface: outside the certified scope of this cut.
MAINTENANCE_CASES: list[tuple[str, str, str | None]] = [
    ("GET", "/api/tasks/cleanup", None),
    ("GET", "/api/tasks/duplicates", None),
    ("POST", "/api/tasks/cleanup/execute", "{}"),
    ("POST", "/api/tasks/duplicates", "{}"),
]

NORMALIZATIONS = [
    "the absolute fixture root path is replaced by the placeholder <ROOT> "
    "before comparing JSON bodies: both servers run on their own copy",
    "the version field of /api/version is replaced by <VERSION>: each build "
    "reports its own version string",
    "the receipt compares the full canonical JSON body (all keys and list "
    "order), the HTTP status and the exact Content-Type; no field, message or "
    "list element is excluded",
    "non-JSON bodies (HTML shell, hashed client assets, unknown-route text) "
    "are compared byte-for-byte and recorded by SHA-256 digest",
]

LIMITATIONS = [
    "Git no versiona los mtimes del fixture: el runner copia el fixture y estampa de forma determinista el instante constante de la grabacion "
    f"({RECORDED_FIXTURE_MTIME_ISO}, 1797512666276000000 ns) antes de arrancar los servidores, de modo que 'lastModified' es estable entre copias sin normalizarlo.",
]


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def fetch(
    port: int,
    method: str,
    path: str,
    body: str | None = None,
    headers: dict[str, str] | None = None,
    timeout: float = 30,
) -> tuple[int, str, bytes]:
    url = f"http://127.0.0.1:{port}{path}"
    data = body.encode("utf-8") if body is not None else None
    request = urllib.request.Request(url, data=data, method=method)
    if data is not None:
        request.add_header("Content-Type", "application/json")
    for name, value in (headers or {}).items():
        request.add_header(name, value)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.status, response.headers.get("Content-Type", ""), response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.headers.get("Content-Type", ""), error.read()
    except Exception as error:  # noqa: BLE001 - the failure is recorded as evidence
        return 0, "", str(error).encode("utf-8")


def raw_fetch(
    port: int, method: str, path: str, headers: dict[str, str] | None = None
) -> tuple[int, str, bytes]:
    """Sends an exact Host/Origin header over a raw socket."""
    lines = [f"{method} {path} HTTP/1.1", f"Host: {headers.pop('Host', '127.0.0.1') if headers else '127.0.0.1'}"]
    for name, value in (headers or {}).items():
        lines.append(f"{name}: {value}")
    lines.append("Connection: close")
    request = ("\r\n".join(lines) + "\r\n\r\n").encode("utf-8")
    with socket.create_connection(("127.0.0.1", port), timeout=10) as stream:
        stream.sendall(request)
        chunks = []
        while True:
            chunk = stream.recv(65536)
            if not chunk:
                break
            chunks.append(chunk)
    raw = b"".join(chunks)
    head, _, body = raw.partition(b"\r\n\r\n")
    head_lines = head.decode("latin-1").split("\r\n")
    status = 0
    if head_lines:
        parts = head_lines[0].split()
        if len(parts) > 1:
            status = int(parts[1])
    content_type = ""
    for line in head_lines[1:]:
        if line.lower().startswith("content-type:"):
            content_type = line.split(":", 1)[1].strip()
    return status, content_type, body


def normalize_json(value: object, root: str) -> object:
    if isinstance(value, str):
        return value.replace(root, "<ROOT>")
    if isinstance(value, list):
        return [normalize_json(entry, root) for entry in value]
    if isinstance(value, dict):
        return {key: normalize_json(entry, root) for key, entry in value.items()}
    return value


def diff_values(left: object, right: object, path: str = "$") -> list[str]:
    if type(left) is not type(right):
        return [f"{path}: type {type(left).__name__}={left!r} vs {type(right).__name__}={right!r}"]
    if isinstance(left, dict):
        out: list[str] = []
        for key in sorted(set(left) | set(right)):
            if key not in left:
                out.append(f"{path}.{key}: missing in candidate, oracle={right[key]!r}")
            elif key not in right:
                out.append(f"{path}.{key}: candidate={left[key]!r}, missing in oracle")
            else:
                out.extend(diff_values(left[key], right[key], f"{path}.{key}"))
        return out
    if isinstance(left, list):
        out = []
        if len(left) != len(right):
            out.append(f"{path}: length {len(left)} vs {len(right)}")
        for index in range(min(len(left), len(right))):
            out.extend(diff_values(left[index], right[index], f"{path}[{index}]"))
        return out
    if left != right:
        return [f"{path}: candidate={left!r} vs oracle={right!r}"]
    return []


def wait_ready(port: int, path: str, process: subprocess.Popen, timeout: float = 60.0) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        if process.poll() is not None:
            return False
        status, _, _ = fetch(port, "GET", path, timeout=5)
        if status == 200:
            return True
        time.sleep(0.2)
    return False


def git_identity(worktree: Path) -> tuple[str, bool]:
    head = subprocess.run(
        ["git", "-C", str(worktree), "rev-parse", "HEAD"],
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()
    status = subprocess.run(
        ["git", "-C", str(worktree), "status", "--porcelain"],
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()
    return head, bool(status)


def candidate_version(binary: Path) -> str:
    result = subprocess.run(
        [str(binary), "--version"], capture_output=True, text=True, check=False
    )
    return result.stdout.strip() or result.stderr.strip()


def run_cargo_tests(
    worktree: Path, arguments: list[str], label: str
) -> dict:
    command = ["cargo", "test", "--offline", *arguments]
    environment = dict(os.environ)
    environment.setdefault(
        "CARGO_TARGET_DIR", "/var/mnt/DiscoChino2-fast/cargo-targets-hdb-16fix"
    )
    result = subprocess.run(
        command,
        cwd=worktree,
        capture_output=True,
        text=True,
        check=False,
        env=environment,
    )
    cases = []
    for line in result.stdout.splitlines():
        stripped = line.strip()
        if stripped.startswith("test ") and stripped.endswith("... ok"):
            cases.append(
                {"name": stripped[5:].split("...")[0].strip(), "status": "PASS"}
            )
        elif stripped.startswith("test ") and "FAILED" in stripped:
            cases.append(
                {"name": stripped[5:].split("...")[0].strip(), "status": "FAIL"}
            )
    passed = sum(1 for case in cases if case["status"] == "PASS")
    failed = sum(1 for case in cases if case["status"] == "FAIL")
    return {
        "instrument": "cargo test --offline " + " ".join(arguments),
        "label": label,
        "exit_code": result.returncode,
        "passed": passed,
        "failed": failed,
        "cases": cases,
        "stderr_tail": result.stderr[-2000:] if result.returncode != 0 else "",
    }


def driver_case(driver: dict, names: list[str]) -> dict:
    by_name = {case["name"]: case["status"] for case in driver["cases"]}
    observed = {name: by_name.get(name, "MISSING") for name in names}
    passed = all(status == "PASS" for status in observed.values()) and driver["exit_code"] == 0
    return {"status": "PASS" if passed else "FAIL", "tests": observed}


def audit_project_file(address: int, audited_root: Path) -> list[dict]:
    cases: list[dict] = []
    os.symlink("/etc/passwd", audited_root / "backlog" / "docs" / "escape-link.md")
    os.symlink(
        audited_root / "missing-target.md",
        audited_root / "backlog" / "docs" / "broken-link.md",
    )

    def expect(case_id: str, path: str, status: int, message: str, contains: str | None, absent: str | None) -> None:
        observed_status, content_type, payload = fetch(address, "GET", path)
        text = payload.decode("utf-8", "replace")
        # Project-file errors answer with a JSON envelope carrying the message.
        try:
            parsed = json.loads(text)
        except ValueError:
            parsed = None
        error_message = (
            parsed.get("error") if isinstance(parsed, dict) else text
        )
        ok = observed_status == status and error_message == message
        if contains is not None:
            ok = ok and contains in text
        if absent is not None:
            ok = ok and absent not in text
        cases.append(
            {
                "id": case_id,
                "channel": "audited",
                "status": "PASS" if ok else "FAIL",
                "request": path,
                "expected_status": status,
                "observed_status": observed_status,
                "content_type": content_type,
                "observed_body": text[:200],
                "leak_checked": absent,
            }
        )

    expect(
        "audited:project-file-symlink-outside",
        "/api/project-file?path=backlog/docs/escape-link.md",
        403,
        "backlog/docs/escape-link.md is outside the project folder.",
        None,
        "root:",
    )
    expect(
        "audited:project-file-broken-symlink",
        "/api/project-file?path=backlog/docs/broken-link.md",
        404,
        "backlog/docs/broken-link.md is not in this checkout.",
        None,
        None,
    )
    expect(
        "audited:project-file-absolute-path",
        "/api/project-file?path=/etc/passwd",
        403,
        "/etc/passwd is outside the project folder.",
        None,
        "root:",
    )
    observed_status, content_type, payload = fetch(
        address, "GET", "/api/project-file?path=backlog/../backlog/config.yml"
    )
    text = payload.decode("utf-8", "replace")
    cases.append(
        {
            "id": "audited:project-file-relative-sibling",
            "channel": "audited",
            "status": "PASS"
            if observed_status == 200 and "project_name" in text and "backlog/../backlog/config.yml" in text
            else "FAIL",
            "request": "/api/project-file?path=backlog/../backlog/config.yml",
            "expected_status": 200,
            "observed_status": observed_status,
            "content_type": content_type,
            "observed_body_excerpt": text[:200],
        }
    )
    expect(
        "audited:project-file-folder",
        "/api/project-file?path=backlog/tasks",
        422,
        "backlog/tasks is a folder, not a file.",
        None,
        None,
    )
    expect(
        "audited:project-file-empty-path",
        "/api/project-file?path=",
        400,
        "The file path is empty or not valid.",
        None,
        None,
    )
    return cases


def audit_create_lock(address: int, audited_root: Path) -> dict:
    lock_dir = audited_root / "backlog" / ".locks" / "create"
    lock_dir.mkdir(parents=True, exist_ok=True)
    outcome: dict[str, object] = {}

    def create_request() -> None:
        outcome["create"] = fetch(
            address, "POST", "/api/tasks", json.dumps({"title": "Blocked by create lock"})
        )

    thread = threading.Thread(target=create_request, daemon=True)
    thread.start()
    time.sleep(0.35)
    started = time.monotonic()
    status, _, body = fetch(address, "GET", "/api/tasks")
    elapsed = time.monotonic() - started
    pending_alive = thread.is_alive()
    shutil.rmtree(lock_dir)
    thread.join(timeout=15)
    created = outcome.get("create")
    create_status = created[0] if created else 0
    create_body = created[2].decode("utf-8", "replace") if created else ""
    ok = (
        status == 200
        and elapsed < 1.0
        and pending_alive
        and create_status == 201
    )
    return {
        "id": "audited:create-lock-does-not-block-reads",
        "channel": "audited",
        "status": "PASS" if ok else "FAIL",
        "get_status": status,
        "get_elapsed_ms": round(elapsed * 1000, 1),
        "create_was_pending_before_release": pending_alive,
        "create_status_after_release": create_status,
        "create_body_excerpt": create_body[:200],
        "get_body_excerpt": body.decode("utf-8", "replace")[:200],
    }


def audit_stale_create_lock(address: int, audited_root: Path) -> dict:
    lock_dir = audited_root / "backlog" / ".locks" / "create"
    lock_dir.mkdir(parents=True, exist_ok=True)
    old = time.time() - 25
    os.utime(lock_dir, (old, old))
    started = time.monotonic()
    status, _, body = fetch(
        address, "POST", "/api/tasks", json.dumps({"title": "Reclaims the stale lock"})
    )
    elapsed = time.monotonic() - started
    ok = status == 201 and elapsed < 5.0
    return {
        "id": "audited:create-lock-stale-recovery",
        "channel": "audited",
        "status": "PASS" if ok else "FAIL",
        "status_code": status,
        "elapsed_ms": round(elapsed * 1000, 1),
        "body_excerpt": body.decode("utf-8", "replace")[:200],
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="HDB-16 receipt")
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--output", default=str(REPO / "compat" / "evidence" / "hdb-16" / "receipt.json"))
    parser.add_argument("--worktree", default=str(REPO))
    parser.add_argument("--skip-oracle", action="store_true")
    arguments = parser.parse_args()

    binary = Path(arguments.candidate_bin).resolve()
    worktree = Path(arguments.worktree).resolve()
    head, dirty = git_identity(worktree)

    cases: list[dict] = []
    with tempfile.TemporaryDirectory(prefix="hdb16-") as workspace:
        candidate_root = copy_fixture(FIXTURE, Path(workspace) / "candidate")
        oracle_root = copy_fixture(FIXTURE, Path(workspace) / "oracle")
        audited_root = copy_fixture(FIXTURE, Path(workspace) / "audited")
        candidate_port = free_port()
        oracle_port = free_port()
        audited_port = free_port()
        candidate = subprocess.Popen(
            [str(binary), "browser", "--port", str(candidate_port), "--host", "127.0.0.1"],
            cwd=candidate_root,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        oracle = None
        audited = None
        try:
            candidate_ready = wait_ready(candidate_port, "/api/status", candidate)
            if not arguments.skip_oracle and ORACLE is not None:
                oracle = subprocess.Popen(
                    [
                        str(ORACLE),
                        "browser",
                        "--port",
                        str(oracle_port),
                        "--host",
                        "127.0.0.1",
                        "--no-open",
                    ],
                    cwd=oracle_root,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                    text=True,
                    env={**os.environ, "BACKLOG_BROWSER_AUTO_OPEN": "false"},
                )
                oracle_ready = wait_ready(oracle_port, "/api/status", oracle)
            else:
                oracle_ready = False

            for method, path, body in DIFFERENTIAL_CASES:
                candidate_response = fetch(candidate_port, method, path, body)
                case_id = f"http:{method} {path}"
                if not candidate_ready:
                    cases.append(
                        {
                            "id": case_id,
                            "channel": "http",
                            "status": "BLOCKED",
                            "reason": "the candidate server did not become ready",
                        }
                    )
                    continue
                if not oracle_ready:
                    cases.append(
                        {
                            "id": case_id,
                            "channel": "http",
                            "status": "BLOCKED",
                            "reason": "the oracle server did not become ready",
                            "candidate": {
                                "status": candidate_response[0],
                                "content_type": candidate_response[1],
                            },
                        }
                    )
                    continue
                oracle_response = fetch(oracle_port, method, path, body)
                candidate_status, candidate_type, candidate_body = candidate_response
                oracle_status, oracle_type, oracle_body = oracle_response
                detail: dict[str, object] = {}
                differences: list[str] = []
                if candidate_status != oracle_status:
                    differences.append(f"status {candidate_status} vs {oracle_status}")
                if candidate_type != oracle_type:
                    differences.append(f"content-type {candidate_type!r} vs {oracle_type!r}")
                is_json = (
                    candidate_type.split(";")[0].strip().lower() == "application/json"
                    and oracle_type.split(";")[0].strip().lower() == "application/json"
                )
                if is_json:
                    try:
                        candidate_json = normalize_json(
                            json.loads(candidate_body.decode("utf-8")), str(candidate_root)
                        )
                        oracle_json = normalize_json(
                            json.loads(oracle_body.decode("utf-8")), str(oracle_root)
                        )
                        if path == "/api/version":
                            if isinstance(candidate_json, dict) and "version" in candidate_json:
                                candidate_json["version"] = "<VERSION>"
                            if isinstance(oracle_json, dict) and "version" in oracle_json:
                                oracle_json["version"] = "<VERSION>"
                        differences.extend(diff_values(candidate_json, oracle_json))
                        detail["body_equal"] = not differences
                        detail["body_sha256_candidate"] = sha256_bytes(
                            json.dumps(candidate_json, sort_keys=True, ensure_ascii=False).encode("utf-8")
                        )
                        detail["body_sha256_oracle"] = sha256_bytes(
                            json.dumps(oracle_json, sort_keys=True, ensure_ascii=False).encode("utf-8")
                        )
                    except (UnicodeDecodeError, json.JSONDecodeError) as error:
                        differences.append(f"invalid JSON body: {error}")
                else:
                    if candidate_body != oracle_body:
                        differences.append(
                            f"body bytes differ: candidate {len(candidate_body)} B vs oracle {len(oracle_body)} B"
                        )
                    detail["body_equal"] = candidate_body == oracle_body
                    detail["body_sha256_candidate"] = sha256_bytes(candidate_body)
                    detail["body_sha256_oracle"] = sha256_bytes(oracle_body)
                    detail["body_bytes"] = len(candidate_body)
                if differences:
                    detail["differences"] = differences[:25]
                    detail["difference_count"] = len(differences)
                status = (
                    "PASS"
                    if candidate_status == oracle_status
                    and candidate_type == oracle_type
                    and not differences
                    else "FAIL"
                )
                cases.append(
                    {
                        "id": case_id,
                        "channel": "http",
                        "status": status,
                        "candidate": {
                            "status": candidate_status,
                            "content_type": candidate_type,
                        },
                        "oracle": {
                            "status": oracle_status,
                            "content_type": oracle_type,
                        },
                        "detail": detail,
                    }
                )

            if not candidate_ready:
                cases.append(
                    {
                        "id": "audited:server-not-ready",
                        "channel": "audited",
                        "status": "BLOCKED",
                        "reason": "the candidate server did not become ready",
                    }
                )
            else:
                for method, path, body in MAINTENANCE_CASES:
                    response = fetch(candidate_port, method, path, body)
                    honest = response[0] == 501 and b"error" in response[2]
                    cases.append(
                        {
                            "id": f"http:{method} {path}",
                            "channel": "audited",
                            "status": "PASS" if honest else "FAIL",
                            "scope": "PAR-21 out of the certified scope of this cut",
                            "candidate": {
                                "status": response[0],
                                "content_type": response[1],
                            },
                        }
                    )

                host_headers = {"Host": "evil.example.com"}
                host_status, host_type, host_body = raw_fetch(
                    candidate_port, "GET", "/api/tasks", host_headers
                )
                oracle_host = None
                if oracle is not None and oracle_ready:
                    oracle_host = raw_fetch(
                        oracle_port, "GET", "/api/tasks", {"Host": "evil.example.com"}
                    )
                host_ok = (
                    host_status == 403
                    and host_type == "text/plain;charset=utf-8"
                    and host_body == b"Forbidden"
                    and (oracle_host is None or oracle_host[0] == 403)
                )
                cases.append(
                    {
                        "id": "audited:host-guard",
                        "channel": "audited",
                        "status": "PASS" if host_ok else "FAIL",
                        "request": "Host: evil.example.com",
                        "expected_status": 403,
                        "observed_status": host_status,
                        "content_type": host_type,
                        "body": host_body.decode("utf-8", "replace"),
                        "oracle_status": oracle_host[0] if oracle_host else None,
                    }
                )
                origin_headers = {"Host": "127.0.0.1", "Origin": "http://evil.example.com"}
                origin_status, _, origin_body = raw_fetch(
                    candidate_port, "GET", "/api/tasks", dict(origin_headers)
                )
                cases.append(
                    {
                        "id": "audited:origin-guard",
                        "channel": "audited",
                        "status": "PASS" if origin_status == 403 else "FAIL",
                        "request": "Origin: http://evil.example.com",
                        "expected_status": 403,
                        "observed_status": origin_status,
                        "body": origin_body.decode("utf-8", "replace"),
                    }
                )

                audited = subprocess.Popen(
                    [str(binary), "browser", "--port", str(audited_port), "--host", "127.0.0.1"],
                    cwd=audited_root,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                    text=True,
                )
                if wait_ready(audited_port, "/api/status", audited):
                    cases.extend(audit_project_file(audited_port, audited_root))
                    cases.append(audit_create_lock(audited_port, audited_root))
                    cases.append(audit_stale_create_lock(audited_port, audited_root))

                    created = fetch(
                        audited_port,
                        "POST",
                        "/api/tasks",
                        json.dumps({"title": "Receipt task"}),
                    )
                    task_id = ""
                    try:
                        task_id = json.loads(created[2].decode("utf-8")).get("id", "")
                    except (UnicodeDecodeError, json.JSONDecodeError):
                        task_id = ""
                    stale = fetch(
                        audited_port,
                        "PUT",
                        f"/api/tasks/{task_id}",
                        json.dumps(
                            {
                                "title": "Stale receipt edit",
                                "expectedRevision": "0" * 64,
                            }
                        ),
                    )
                    cases.append(
                        {
                            "id": "audited:conflict-on-stale-revision",
                            "channel": "audited",
                            "status": "PASS" if stale[0] == 409 else "FAIL",
                            "expected_status": 409,
                            "observed_status": stale[0],
                            "create_status": created[0],
                            "body_excerpt": stale[2].decode("utf-8", "replace")[:200],
                        }
                    )
                else:
                    cases.append(
                        {
                            "id": "audited:audited-server-not-ready",
                            "channel": "audited",
                            "status": "BLOCKED",
                            "reason": "the audited candidate server did not become ready",
                        }
                    )
        finally:
            for process in (candidate, oracle, audited):
                if process is None:
                    continue
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()

    workspace_tests = run_cargo_tests(
        worktree, ["-p", "hodei-boards", "--test", "api_local"], "api_local"
    )
    cases.append(
        {
            "id": "audited:websocket-contract-driver",
            "channel": "audited",
            "status": "PASS"
            if workspace_tests["failed"] == 0
            and workspace_tests["passed"] > 0
            and workspace_tests["exit_code"] == 0
            else "FAIL",
            "driver": workspace_tests,
            "scope": (
                "WebSocket upgrade, external edit, reconnection, configuration "
                "change, single-event local writes, project-file boundary, "
                "create-lock containment and stale recovery are covered by the "
                "Rust driver"
            ),
        }
    )
    for case_id, names in [
        (
            "audited:websocket-single-event",
            ["a_local_mutation_emits_one_tasks_updated_event"],
        ),
        (
            "audited:create-lock-containment-driver",
            [
                "reads_are_not_blocked_by_a_held_create_lock",
                "a_stale_create_lock_is_reclaimed_after_the_stale_interval",
            ],
        ),
        (
            "audited:project-file-boundary-driver",
            ["the_project_file_boundary_rejects_escapes_and_reports_missing"],
        ),
        (
            "audited:websocket-external-edit-and-reconnection-driver",
            ["the_websocket_reports_external_edits_and_survives_a_reconnection"],
        ),
    ]:
        verdict = driver_case(workspace_tests, names)
        cases.append(
            {
                "id": case_id,
                "channel": "audited",
                "status": verdict["status"],
                "tests": verdict["tests"],
            }
        )

    browser_tests = run_cargo_tests(
        worktree, ["-p", "hodei-boards", "--lib", "browser::tests"], "browser_unit"
    )
    browser_verdict = driver_case(
        browser_tests,
        [
            "browser::tests::numeric_hosts_bind_as_given",
            "browser::tests::hostnames_resolve_through_the_system_resolver",
            "browser::tests::an_unresolvable_host_is_reported",
        ],
    )
    cases.append(
        {
            "id": "audited:host-resolution-driver",
            "channel": "audited",
            "status": browser_verdict["status"],
            "tests": browser_verdict["tests"],
            "driver": browser_tests,
        }
    )

    passed = sum(1 for case in cases if case["status"] == "PASS")
    failed = sum(1 for case in cases if case["status"] == "FAIL")
    blocked = sum(1 for case in cases if case["status"] == "BLOCKED")
    receipt = {
        "schema": "hodei-boards/hdb16-receipt@2",
        "task": "HDB-16",
        "surface": "PAR-13",
        "workspace": {"head": head, "dirty": dirty},
        "fixture": str(FIXTURE.relative_to(REPO)),
        "candidate": {
            "binary": str(binary),
            "version": candidate_version(binary),
            "sha256": sha256_file(binary),
        },
        "oracle": {
            "binary": str(ORACLE) if ORACLE else "",
            "sha256": sha256_file(ORACLE) if ORACLE and ORACLE.exists() else "",
        },
        "normalizations": NORMALIZATIONS,
        "limitations": LIMITATIONS,
        "cases": cases,
        "summary": {
            "total": len(cases),
            "passed": passed,
            "failed": failed,
            "blocked": blocked,
        },
    }
    output = Path(arguments.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(receipt["summary"], ensure_ascii=False))
    return 0 if failed == 0 and blocked == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
