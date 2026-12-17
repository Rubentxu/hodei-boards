#!/usr/bin/env python3
"""Run the Rust workspace tests and record an attributed evidence receipt.

The script executes `cargo test --offline --workspace` in the repository,
stores the raw log next to the JSON receipt and records the Git head and
clean/dirty state so the result is attributable to a reviewed revision.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-5" / "workspace-tests.json"
RESULT_RE = re.compile(
    r"^test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored; \d+ measured;"
)


def git_state() -> dict[str, Any]:
    try:
        head = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        status = subprocess.run(
            ["git", "status", "--porcelain", "--untracked-files=normal"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        return {"head": head, "dirty": bool(status)}
    except Exception as exc:  # pragma: no cover - lab attribution only
        return {"error": str(exc)}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    args = parser.parse_args()
    output = Path(args.output)
    log_path = output.with_suffix(".log")
    command = ["cargo", "test", "--offline", "--workspace"]
    process = subprocess.run(
        command,
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        timeout=900,
        env={**__import__("os").environ, "NO_COLOR": "1"},
    )
    workspace = git_state()
    log_text = process.stdout + ("\n--- stderr ---\n" + process.stderr if process.stderr else "")
    log_path.parent.mkdir(parents=True, exist_ok=True)
    log_path.write_text(log_text, encoding="utf-8")
    passed = failed = ignored = 0
    statuses: list[str] = []
    for line in log_text.splitlines():
        match = RESULT_RE.match(line.strip())
        if not match:
            continue
        status, passed_count, failed_count, ignored_count = match.groups()
        statuses.append(status)
        passed += int(passed_count)
        failed += int(failed_count)
        ignored += int(ignored_count)
    ok = process.returncode == 0 and failed == 0 and bool(statuses) and all(
        status == "ok" for status in statuses
    )
    receipt: dict[str, Any] = {
        "schema": "hodei-boards/workspace-tests@1",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": workspace,
        "command": command,
        "exit_code": process.returncode,
        "summary": {
            "test_binaries": len(statuses),
            "passed": passed,
            "failed": failed,
            "ignored": ignored,
        },
        "log": str(log_path.relative_to(REPO_ROOT)) if log_path.is_relative_to(REPO_ROOT) else str(log_path),
        "outcome": "PASS" if ok else "FAIL",
        "reason": None if ok else "cargo test failed or reported non-ok test binaries",
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps({k: receipt[k] for k in ("schema", "workspace", "summary", "outcome")}, indent=2, ensure_ascii=False))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
