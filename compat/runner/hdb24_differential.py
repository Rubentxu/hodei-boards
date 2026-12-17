#!/usr/bin/env python3
"""Differential HTTP evidence for the HDB-24 maintenance routes.

Runs the same scenario against the pinned oracle and the candidate binary,
each on its own fixture copy under /tmp, and records status, body and file
effects per step. Bodies are compared through per-route projections so the
fingerprint value (each implementation hashes its own plan) and full task
objects do not mask real contract differences.
"""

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
from datetime import date, timedelta
from pathlib import Path

CONFIG = """project_name: "HDB-24 Fixture"
default_status: "To Do"
statuses: ["To Do", "In Progress", "Done"]
labels: []
date_format: "yyyy-mm-dd"
task_prefix: "task"
auto_open_browser: false
default_port: 6420
browser_hostname: "127.0.0.1"
remote_operations: false
auto_commit: false
check_active_branches: false
"""

OLD = "2020-01-01T00:00:00Z"
MID = "2026-01-01T00:00:00Z"


def task_text(task_id, title, status, stamp):
    return (
        "---\n"
        f"id: {task_id}\n"
        f"title: {title}\n"
        f"status: {status}\n"
        "assignee: []\n"
        f"created_date: '{stamp}'\n"
        f"updated_date: '{stamp}'\n"
        "labels: []\n"
        "dependencies: []\n"
        "references: []\n"
        "documentation: []\n"
        "modified_files: []\n"
        "---\n\n"
        "## Description\n\n"
        f"{title} refers to TASK-1.\n"
    )


def build_fixture(project: Path) -> None:
    backlog = project / "backlog"
    for directory in ["tasks", "archive/tasks", "drafts", "docs", "decisions", "milestones"]:
        (backlog / directory).mkdir(parents=True, exist_ok=True)
    (backlog / "config.yml").write_text(CONFIG)
    today = date.today().isoformat() + "T00:00:00Z"
    files = {
        "tasks/task-1 - Alpha.md": task_text("TASK-1", "Alpha", "To Do", MID),
        "tasks/task-01 - Beta.md": task_text("TASK-01", "Beta", "To Do", MID),
        "archive/tasks/task-001 - Gamma.md": task_text("TASK-001", "Gamma", "To Do", MID),
        "tasks/task-2 - Old Done.md": task_text("TASK-2", "Old Done", "Done", OLD),
        "tasks/task-3 - Fresh Done.md": task_text("TASK-3", "Fresh Done", "Done", today),
        "tasks/task-4 - Old Open.md": task_text("TASK-4", "Old Open", "To Do", OLD),
        "tasks/task-9 - Blocked Done.md": task_text("TASK-9", "Blocked Done", "Done", OLD),
        "archive/tasks/task-9 - Blocked Done.md": task_text("TASK-99", "Taken", "Done", OLD),
    }
    for relative, content in files.items():
        (backlog / relative).write_text(content)


def listing(project: Path) -> dict:
    backlog = project / "backlog"
    out = {}
    for key, directory in [("tasks", "tasks"), ("archive", "archive/tasks")]:
        folder = backlog / directory
        out[key] = sorted(
            str(path.relative_to(backlog))
            for path in folder.rglob("*.md")
            if path.is_file()
        )
    return out


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Server:
    def __init__(self, kind: str, binary: str, project: Path, work: Path):
        self.kind = kind
        self.project = project
        self.port = free_port()
        self.log = work / f"{kind}.log"
        if kind == "oracle":
            command = [binary, "browser", "-p", str(self.port), "--no-open", "--non-interactive"]
        else:
            command = [binary, "browser", "--port", str(self.port)]
        env = dict(os.environ, BACKLOG_CWD=str(project))
        self.proc = subprocess.Popen(
            command, cwd=project, env=env,
            stdout=self.log.open("wb"), stderr=subprocess.STDOUT,
        )
        deadline = time.time() + 60
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(f"{kind} exited early; see {self.log}")
            try:
                status, _ = self.request("GET", "/api/tasks/cleanup?age=0")
                if status:
                    return
            except OSError:
                time.sleep(0.2)
        raise RuntimeError(f"{kind} did not come up; see {self.log}")

    def stop(self) -> None:
        self.proc.terminate()
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()

    def request(self, method, path, body=None, raw=None, host=None):
        url = f"http://127.0.0.1:{self.port}{path}"
        data = None
        headers = {"Content-Type": "application/json"}
        if raw is not None:
            data = raw.encode()
        elif body is not None:
            data = json.dumps(body).encode()
        if host:
            headers["Host"] = host
        req = urllib.request.Request(url, data=data, method=method, headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=15) as resp:
                return resp.status, parse_body(resp.read().decode("utf-8", "replace"))
        except urllib.error.HTTPError as error:
            return error.code, parse_body(error.read().decode("utf-8", "replace"))


def parse_body(text):
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        return {"_text": text}


def project_change(change):
    return {
        "sourcePath": change.get("sourcePath"),
        "targetPath": change.get("targetPath"),
        "oldId": change.get("oldId"),
        "newId": change.get("newId"),
        "title": change.get("title"),
        "location": change.get("location"),
        "sourceHash": change.get("sourceHash"),
    }


def project_reference(reference):
    return {
        "path": reference.get("path"),
        "line": reference.get("line"),
        "text": (reference.get("text") or "").strip(),
        "ids": reference.get("ids"),
    }


def project_group(group):
    return {
        "id": group.get("id"),
        "tasks": [
            {
                "id": task.get("id"),
                "title": task.get("title"),
                "status": task.get("status"),
                "filePath": task.get("filePath"),
                "source": task.get("source"),
            }
            for task in group.get("tasks", [])
        ],
    }


def short_date(value):
    return value[:10] if isinstance(value, str) else value


def normalize(step, status, body):
    if not isinstance(body, dict):
        return {"_body": body}
    if step.startswith("duplicates_preview"):
        return {
            "groups": [project_group(group) for group in body.get("groups", [])],
            "crossBranchFindings": body.get("crossBranchFindings"),
            "changes": [project_change(change) for change in body.get("changes", [])],
            "references": [project_reference(ref) for ref in body.get("references", [])],
            "referenceScanComplete": body.get("referenceScanComplete"),
            "blockedReasons": body.get("blockedReasons"),
            "repairable": body.get("repairable"),
            "fingerprintPresent": isinstance(body.get("fingerprint"), str) and bool(body.get("fingerprint")),
        }
    if step.startswith("duplicates_post_ok"):
        return {
            "repairedFiles": body.get("repairedFiles"),
            "changes": [project_change(change) for change in body.get("changes", [])],
            "references": [project_reference(ref) for ref in body.get("references", [])],
            "remainingGroups": [project_group(group) for group in body.get("remainingGroups", [])],
        }
    if step == "duplicates_post_readonly_archive":
        # The failure text is each runtime's OS error wording (Bun EACCES vs
        # the candidate's io error); the contract here is the 400 status with
        # an error body and zero renames, which statusMatch/effectsMatch carry.
        return {
            "errorPresent": isinstance(body.get("error"), str) and bool(body.get("error")),
            "repairedFiles": body.get("repairedFiles"),
        }
    if step.startswith("cleanup_preview") or step.startswith("cleanup_age"):
        return {
            "error": body.get("error"),
            "count": body.get("count"),
            "tasks": [
                {
                    "id": task.get("id"),
                    "title": task.get("title"),
                    "createdDate": short_date(task.get("createdDate")),
                    "updatedDate": short_date(task.get("updatedDate")),
                }
                for task in body.get("tasks", [])
            ],
        }
    if step.startswith("execute_"):
        return {
            "success": body.get("success"),
            "movedCount": body.get("movedCount"),
            "totalCount": body.get("totalCount"),
            "failedTasks": body.get("failedTasks"),
            "message": body.get("message"),
            "error": body.get("error"),
        }
    return body


def run_scenario(kind, binary, work: Path):
    project = work / f"project-{kind}"
    build_fixture(project)
    server = Server(kind, binary, project, work)
    steps = []

    def record(name, status, body, note=None):
        steps.append({
            "name": name,
            "status": status,
            "body": body,
            "normalized": normalize(name, status, body) if status is not None else None,
            "effects": listing(project),
            **({"note": note} if note else {}),
        })

    def mutate(name, fn):
        fn()
        record(name, None, None)

    try:
        status, plan = server.request("GET", "/api/tasks/duplicates")
        record("duplicates_preview_initial", status, plan)
        fingerprint = plan.get("fingerprint", "") if isinstance(plan, dict) else ""

        status, body = server.request("POST", "/api/tasks/duplicates", body={})
        record("duplicates_post_missing_fingerprint", status, body)
        status, body = server.request("POST", "/api/tasks/duplicates", body={"fingerprint": "   "})
        record("duplicates_post_blank_fingerprint", status, body)
        status, body = server.request("POST", "/api/tasks/duplicates", body={"fingerprint": 123})
        record("duplicates_post_numeric_fingerprint", status, body)
        status, body = server.request("POST", "/api/tasks/duplicates", raw="")
        record("duplicates_post_no_body", status, body)

        # A planned target taken after the preview stales the fingerprint:
        # both implementations must answer 409 and rename nothing (the
        # squatter file itself is the only listing difference the probe made).
        squatter = project / "backlog/archive/tasks/task-101 - Gamma.md"

        def occupy_archive_target():
            squatter.write_text(task_text("TASK-101", "GammaSquatter", "To Do", MID))

        mutate("mutate_occupy_archive_target", occupy_archive_target)
        status, body = server.request("POST", "/api/tasks/duplicates", body={"fingerprint": fingerprint})
        record("duplicates_post_occupied_target", status, body)
        mutate("mutate_remove_squatter", lambda: squatter.unlink())

        changed_rel = plan["changes"][0]["sourcePath"]
        changed_path = project / changed_rel
        original = changed_path.read_bytes()
        mutate("mutate_first_change_source", lambda: changed_path.write_bytes(original + b"\nConcurrent edit\n"))
        status, body = server.request("POST", "/api/tasks/duplicates", body={"fingerprint": fingerprint})
        record("duplicates_post_stale_fingerprint", status, body)
        mutate("restore_first_change_source", lambda: changed_path.write_bytes(original))
        status, body = server.request("POST", "/api/tasks/duplicates", body={"fingerprint": fingerprint})
        record("duplicates_post_ok", status, body)
        status, body = server.request("GET", "/api/tasks/duplicates")
        record("duplicates_preview_after", status, body)

        for name, path in [
            ("cleanup_no_age", "/api/tasks/cleanup"),
            ("cleanup_age_empty", "/api/tasks/cleanup?age="),
            ("cleanup_age_text", "/api/tasks/cleanup?age=abc"),
            ("cleanup_age_negative", "/api/tasks/cleanup?age=-1"),
            ("cleanup_age_float", "/api/tasks/cleanup?age=3.9"),
            ("cleanup_preview_age30", "/api/tasks/cleanup?age=30"),
            ("cleanup_preview_age0", "/api/tasks/cleanup?age=0"),
        ]:
            status, body = server.request("GET", path)
            record(name, status, body)

        execute_cases = [
            ("execute_no_body", None, ""),
            ("execute_not_json", None, "not json"),
            ("execute_age_field", {"age": 3}, None),
            ("execute_empty_list", {"taskIds": []}, None),
            ("execute_numeric_entry", {"taskIds": ["TASK-2", 1]}, None),
            ("execute_blank_entry", {"taskIds": ["TASK-2", " "]}, None),
        ]
        for name, payload, raw in execute_cases:
            status, body = server.request("POST", "/api/tasks/cleanup/execute", body=payload, raw=raw)
            record(name, status, body)

        done_path = project / "backlog/tasks/task-2 - Old Done.md"
        done_original = done_path.read_text()

        def reopen():
            done_path.write_text(done_original.replace("status: Done", "status: To Do", 1))
            (project / "backlog/tasks/task-5 - Late Done.md").write_text(
                task_text("TASK-5", "Late Done", "Done", OLD))

        mutate("mutate_reopen_and_add_late", reopen)
        status, body = server.request("POST", "/api/tasks/cleanup/execute", body={"taskIds": ["TASK-2"]})
        record("execute_previewed_reopened", status, body)
        status, body = server.request("POST", "/api/tasks/cleanup/execute", body={"taskIds": ["TASK-3", "TASK-9"]})
        record("execute_partial_failure", status, body)
        status, body = server.request("POST", "/api/tasks/cleanup/execute", body={"taskIds": ["TASK-3"]})
        record("execute_already_archived", status, body)
        status, body = server.request("POST", "/api/tasks/cleanup/execute", body={"taskIds": ["TASK-77"]})
        record("execute_unknown", status, body)

        # Atomicity: a second duplicate group whose board rename succeeds
        # while its archive rename cannot be written. Both implementations
        # must fail the whole repair and leave every file where it was.
        def add_second_group():
            (project / "backlog/tasks/task-21 - T1.md").write_text(
                task_text("TASK-21", "T1", "To Do", MID))
            (project / "backlog/tasks/task-21 - T2.md").write_text(
                task_text("TASK-21", "T2", "To Do", MID))
            (project / "backlog/archive/tasks/task-21 - T3.md").write_text(
                task_text("TASK-21", "T3", "To Do", MID))

        mutate("mutate_add_second_duplicate_group", add_second_group)
        status, plan2 = server.request("GET", "/api/tasks/duplicates")
        record("duplicates_preview_second", status, plan2)
        fingerprint2 = plan2.get("fingerprint", "") if isinstance(plan2, dict) else ""
        archive_tasks_dir = project / "backlog/archive/tasks"
        mutate("mutate_chmod_archive_readonly", lambda: os.chmod(archive_tasks_dir, 0o555))
        try:
            status, body = server.request(
                "POST", "/api/tasks/duplicates", body={"fingerprint": fingerprint2})
        finally:
            os.chmod(archive_tasks_dir, 0o755)
        record("duplicates_post_readonly_archive", status, body)
        status, body = server.request(
            "POST", "/api/tasks/duplicates", body={"fingerprint": fingerprint2})
        record("duplicates_post_ok_second", status, body)

        status, body = server.request("GET", "/api/tasks/duplicates", host="evil.example.com")
        record("host_guard_duplicates", status, body)
    finally:
        server.stop()
    return {"kind": kind, "project": str(project), "steps": steps}


def sha256_of(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--oracle-bin", required=True)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--keep-work", action="store_true")
    args = parser.parse_args()

    work = Path(tempfile.mkdtemp(prefix="hdb24-differential-"))
    try:
        oracle = run_scenario("oracle", args.oracle_bin, work)
        candidate = run_scenario("candidate", args.candidate_bin, work)
    finally:
        if not args.keep_work:
            shutil.rmtree(work, ignore_errors=True)

    comparison = []
    oracle_steps = {step["name"]: step for step in oracle["steps"]}
    for cand_step in candidate["steps"]:
        name = cand_step["name"]
        or_step = oracle_steps[name]
        entry = {
            "name": name,
            "statusMatch": cand_step["status"] == or_step["status"],
            "bodyMatch": cand_step["normalized"] == or_step["normalized"],
            "effectsMatch": cand_step["effects"] == or_step["effects"],
        }
        entry["match"] = all(entry[key] for key in ("statusMatch", "bodyMatch", "effectsMatch"))
        comparison.append(entry)

    report = {
        "schema": "hodei-boards/hdb24-http-differential@1",
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "oracle": {
            "binary": args.oracle_bin,
            "sha256": sha256_of(Path(args.oracle_bin)),
        },
        "candidate": {
            "binary": args.candidate_bin,
            "sha256": sha256_of(Path(args.candidate_bin)),
        },
        "servers": [oracle, candidate],
        "comparison": comparison,
        "summary": {
            "total": len(comparison),
            "match": sum(1 for entry in comparison if entry["match"]),
            "diff": [entry["name"] for entry in comparison if not entry["match"]],
        },
    }
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    print(json.dumps(report["summary"], indent=2))
    for entry in comparison:
        if not entry["match"]:
            print("DIFF", entry)
    return 0


if __name__ == "__main__":
    sys.exit(main())
