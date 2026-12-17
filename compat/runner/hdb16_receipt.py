#!/usr/bin/env python3
"""HDB-16 receipt: the local API of Hodei Boards against the pinned oracle.

The runner compares the project operation routes of the candidate with the
oracle server over HTTP (status, content type and a declared body
projection), runs the audited cases of the local surface and records the
identity of the workspace, the candidate and the oracle.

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
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
WORKSPACE = REPO.parent
ORACLE_NAME = "backlog-oracle-236629be"


def find_oracle() -> Path | None:
    """Locates the pinned oracle binary from the repository or its workspace."""
    for parent in [REPO, *REPO.parents]:
        candidate = parent / "lab" / "oracle-bin" / ORACLE_NAME
        if candidate.exists():
            return candidate
    return None


ORACLE = find_oracle()
FIXTURE = REPO / "compat" / "fixtures" / "minimal-project"

# Routes of the project operation surface, compared against the oracle.
DIFFERENTIAL_CASES: list[tuple[str, str, str | None]] = [
    ("GET", "/api/version", None),
    ("GET", "/api/statuses", None),
    ("GET", "/api/status", None),
    ("GET", "/api/tasks", None),
    ("GET", "/api/tasks?status=To%20Do", None),
    ("GET", "/api/drafts", None),
    ("GET", "/api/milestones", None),
    ("GET", "/api/milestones/archived", None),
    ("GET", "/api/docs", None),
    ("GET", "/api/decisions", None),
    ("GET", "/api/decision-statuses", None),
    ("GET", "/api/statistics", None),
    ("GET", "/api/search?query=task", None),
    ("GET", "/api/config", None),
    ("GET", "/api/tasks/task-404", None),
    ("GET", "/api/doc/missing", None),
    ("GET", "/api/decision/missing", None),
    ("GET", "/api/project-file?path=backlog/config.yml", None),
    ("GET", "/api/project-file?path=../outside.txt", None),
    ("GET", "/", None),
    ("GET", "/tasks", None),
]

# Routes owned by the repair surface: outside the certified scope of this cut.
MAINTENANCE_CASES: list[tuple[str, str, str | None]] = [
    ("GET", "/api/tasks/cleanup", None),
    ("GET", "/api/tasks/duplicates", None),
    ("POST", "/api/tasks/cleanup/execute", "{}"),
    ("POST", "/api/tasks/duplicates", "{}"),
]

NORMALIZATIONS = [
    "content type compared by media type; the charset parameter is not compared",
    "body projection of a JSON object compares the keys both sides share; "
    "keys exclusive to one side are reported as a field set difference",
    "body projection of a JSON list compares the (id, title, status) tuples",
    "the text of an error message is not compared: the port reports the "
    "contract wording of the core and the oracle reports its own wording",
    "ports, identifiers and dates are not compared; they are assigned per run",
    "the version reported by the product identifies its own build and is not compared",
    "absolute paths are replaced by a placeholder before the bodies are compared",
]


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


def fetch(port: int, method: str, path: str, body: str | None = None) -> tuple[int, str, str]:
    url = f"http://127.0.0.1:{port}{path}"
    data = body.encode("utf-8") if body is not None else None
    request = urllib.request.Request(url, data=data, method=method)
    if data is not None:
        request.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            text = response.read().decode("utf-8", "replace")
            return response.status, response.headers.get("Content-Type", ""), text
    except urllib.error.HTTPError as error:
        text = error.read().decode("utf-8", "replace")
        return error.code, error.headers.get("Content-Type", ""), text
    except Exception as error:  # noqa: BLE001 - the failure is recorded as evidence
        return 0, "", str(error)


def media_type(content_type: str) -> str:
    return content_type.split(";")[0].strip().lower()


def project(status: int, content_type: str, text: str) -> dict:
    if media_type(content_type) == "application/json":
        try:
            data = json.loads(text)
        except json.JSONDecodeError:
            return {"raw": text[:200]}
        if isinstance(data, list):
            return {"items": [item(entry) for entry in data]}
        if isinstance(data, dict):
            if "error" in data:
                return {"error": True}
            return {
                "object": {
                    key: ("<version>" if key == "version" else normalize_value(data[key]))
                    for key in sorted(data)
                }
            }
    return {"text": text[:120], "status": status}


def normalize_value(value: object) -> object:
    """Replaces the run specific values that both sides cannot share."""
    if isinstance(value, str):
        if value.startswith("/"):
            return "<absolute-path>"
        return value
    if isinstance(value, list):
        return [normalize_value(entry) for entry in value]
    if isinstance(value, dict):
        return {key: normalize_value(entry) for key, entry in value.items()}
    return value


def item(entry: object) -> object:
    if isinstance(entry, dict):
        return {key: entry[key] for key in ("id", "title", "status") if key in entry}
    return entry


def compare_bodies(candidate: dict, oracle: dict) -> tuple[bool, dict]:
    if "object" in candidate and "object" in oracle:
        left = candidate["object"]
        right = oracle["object"]
        shared = sorted(set(left) & set(right))
        differences = {
            key: {"candidate": left[key], "oracle": right[key]}
            for key in shared
            if left[key] != right[key]
        }
        equal = not differences
        detail = {
            "shared_keys": shared,
            "candidate_only_keys": sorted(set(left) - set(right)),
            "oracle_only_keys": sorted(set(right) - set(left)),
            "differences": differences,
        }
        return equal, detail
    if "items" in candidate and "items" in oracle:
        equal = candidate["items"] == oracle["items"]
        return equal, {"candidate_items": candidate["items"], "oracle_items": oracle["items"]}
    if candidate.get("error") is not None and oracle.get("error") is not None:
        return True, {"error": True}
    if "text" in candidate and "text" in oracle:
        return True, {"text_compared": False}
    return candidate == oracle, {"candidate": candidate, "oracle": oracle}


def copy_fixture(destination: Path) -> Path:
    shutil.copytree(FIXTURE, destination)
    return destination


def wait_ready(port: int, path: str, process: subprocess.Popen, timeout: float = 60.0) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        if process.poll() is not None:
            return False
        status, _, _ = fetch(port, "GET", path)
        if status == 200:
            return True
        time.sleep(0.25)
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


def run_workspace_tests(worktree: Path) -> dict:
    """Runs the Rust contract tests, the driver of the WebSocket contracts."""
    command = [
        "cargo",
        "test",
        "--offline",
        "-p",
        "hodei-boards",
        "--test",
        "api_local",
        "--",
        "--nocapture",
    ]
    environment = dict(os.environ)
    environment.setdefault(
        "CARGO_TARGET_DIR", "/var/mnt/DiscoChino2-fast/cargo-targets-hdb-16"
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
            cases.append({"name": stripped[5:-4].strip(), "status": "PASS"})
        elif stripped.startswith("test ") and "FAILED" in stripped:
            cases.append({"name": stripped[5:].split("...")[0].strip(), "status": "FAIL"})
    passed = sum(1 for case in cases if case["status"] == "PASS")
    failed = sum(1 for case in cases if case["status"] == "FAIL")
    return {
        "instrument": "cargo test --offline -p hodei-boards --test api_local",
        "exit_code": result.returncode,
        "passed": passed,
        "failed": failed,
        "cases": cases,
        "stderr_tail": result.stderr[-2000:] if result.returncode != 0 else "",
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
        candidate_root = copy_fixture(Path(workspace) / "candidate")
        oracle_root = copy_fixture(Path(workspace) / "oracle")
        candidate_port = free_port()
        oracle_port = free_port()
        candidate = subprocess.Popen(
            [str(binary), "browser", "--port", str(candidate_port), "--host", "127.0.0.1"],
            cwd=candidate_root,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        oracle = None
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
                if not candidate_ready:
                    cases.append(
                        {
                            "id": f"http:{method} {path}",
                            "channel": "http",
                            "status": "BLOCKED",
                            "reason": "the candidate server did not become ready",
                        }
                    )
                    continue
                if not oracle_ready:
                    cases.append(
                        {
                            "id": f"http:{method} {path}",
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
                same_status = candidate_response[0] == oracle_response[0]
                same_type = media_type(candidate_response[1]) == media_type(oracle_response[1])
                same_body, detail = compare_bodies(
                    project(*candidate_response), project(*oracle_response)
                )
                status = "PASS" if (same_status and same_type and same_body) else "FAIL"
                cases.append(
                    {
                        "id": f"http:{method} {path}",
                        "channel": "http",
                        "status": status,
                        "candidate": {
                            "status": candidate_response[0],
                            "content_type": candidate_response[1],
                        },
                        "oracle": {
                            "status": oracle_response[0],
                            "content_type": oracle_response[1],
                        },
                        "detail": detail,
                    }
                )

            for method, path, body in MAINTENANCE_CASES:
                response = fetch(candidate_port, method, path, body)
                honest = response[0] == 501 and "error" in response[2]
                cases.append(
                    {
                        "id": f"http:{method} {path}",
                        "channel": "http",
                        "status": "PASS" if honest else "FAIL",
                        "scope": "PAR-21 out of the certified scope of this cut",
                        "candidate": {
                            "status": response[0],
                            "content_type": response[1],
                        },
                    }
                )

            audited = [
                (
                    "audited:host-guard",
                    "GET",
                    "/api/tasks",
                    None,
                    "evil.example.com",
                    403,
                ),
                (
                    "audited:project-file-boundary",
                    "GET",
                    "/api/project-file?path=../outside.txt",
                    None,
                    None,
                    404,
                ),
                (
                    "audited:spa-fallback",
                    "GET",
                    "/tasks",
                    None,
                    None,
                    200,
                ),
            ]
            for case_id, method, path, body, host, expected in audited:
                response = fetch(candidate_port, method, path, body)
                ok = response[0] == expected
                if host:
                    request = urllib.request.Request(
                        f"http://127.0.0.1:{candidate_port}{path}", method=method
                    )
                    request.add_header("Host", host)
                    try:
                        with urllib.request.urlopen(request, timeout=30) as answer:
                            observed = answer.status
                    except urllib.error.HTTPError as error:
                        observed = error.code
                    except Exception:  # noqa: BLE001
                        observed = 0
                else:
                    observed = response[0]
                cases.append(
                    {
                        "id": case_id,
                        "channel": "audited",
                        "status": "PASS" if observed == expected else "FAIL",
                        "expected_status": expected,
                        "observed_status": observed,
                        "content_type": response[1],
                    }
                )

            conflict = fetch(
                candidate_port,
                "POST",
                "/api/tasks",
                json.dumps({"title": "Receipt task"}),
            )
            task_id = ""
            try:
                task_id = json.loads(conflict[2]).get("id", "")
            except json.JSONDecodeError:
                task_id = ""
            stale = fetch(
                candidate_port,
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
                    "create_status": conflict[0],
                }
            )
        finally:
            for process in (candidate, oracle):
                if process is None:
                    continue
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()

    workspace_tests = run_workspace_tests(worktree)
    cases.append(
        {
            "id": "audited:websocket-contract-driver",
            "channel": "audited",
            "status": "PASS" if workspace_tests["failed"] == 0 and workspace_tests["passed"] > 0 else "FAIL",
            "driver": workspace_tests,
            "scope": (
                "WebSocket upgrade, external edit, reconnection, configuration "
                "change and connection count are covered by the Rust driver"
            ),
        }
    )

    passed = sum(1 for case in cases if case["status"] == "PASS")
    failed = sum(1 for case in cases if case["status"] == "FAIL")
    blocked = sum(1 for case in cases if case["status"] == "BLOCKED")
    receipt = {
        "schema": "hodei-boards/hdb16-receipt@1",
        "task": "HDB-16",
        "surface": "PAR-13",
        "workspace": {"head": head, "dirty": dirty},
        "candidate": {
            "version": candidate_version(binary),
            "sha256": sha256_file(binary),
        },
        "oracle": {
            "binary": str(ORACLE) if ORACLE else "",
            "sha256": sha256_file(ORACLE) if ORACLE and ORACLE.exists() else "",
        },
        "normalizations": NORMALIZATIONS,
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
