#!/usr/bin/env python3
"""HDB-22 receipt: hosted mutations journal/coordination evidence.

Runs, offline and attributed to the current git HEAD:

- the store contract suite on the local SQLite profile
  (`cargo test -p hodei-boards-store`),
- the same suite on the hosted PostgreSQL profile against a real
  temporary PostgreSQL instance (`initdb`/`pg_ctl` under /tmp on an
  ephemeral port, stopped and removed afterwards),
- the audit-outbox adapter tests of the `hodei-boards` crate,
- `cargo fmt --all --check`.

Writes `compat/evidence/hdb-22/receipt.json`. A profile that was not
executed is recorded as FAIL/NOT_RUN for its cases, never as PASS.

Usage: python3 compat/runner/hdb22_receipt.py
"""

import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-22" / "receipt.json"


def run(cmd, env_extra=None, timeout=None):
    env = dict(os.environ)
    if env_extra:
        env.update(env_extra)
    proc = subprocess.run(
        cmd, cwd=str(REPO), env=env, capture_output=True, text=True, timeout=timeout
    )
    return proc.returncode, proc.stdout, proc.stderr


def test_counts(stdout, stderr):
    passed = failed = 0
    for line in (stdout + stderr).splitlines():
        match = re.search(r"test result: \w+\. (\d+) passed; (\d+) failed", line)
        if match:
            passed += int(match.group(1))
            failed += int(match.group(2))
    return passed, failed


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class TempPostgres:
    def __init__(self):
        self.data = Path(tempfile.mkdtemp(prefix="hdb22-pgdata-"))
        self.sock = Path(tempfile.mkdtemp(prefix="hdb22-pgsock-"))
        self.port = free_port()
        self.version = None
        self.started = False

    def start(self):
        initdb = shutil.which("initdb")
        pg_ctl = shutil.which("pg_ctl")
        psql = shutil.which("psql")
        if not (initdb and pg_ctl and psql):
            raise RuntimeError("initdb/pg_ctl/psql not found on PATH")
        subprocess.run(
            [initdb, "-D", str(self.data), "-U", "postgres", "--auth=trust"],
            capture_output=True, text=True, check=True,
        )
        subprocess.run(
            [
                pg_ctl, "-D", str(self.data), "-l", str(self.data / "pg.log"),
                "-w", "-o", f"-p {self.port} -h 127.0.0.1 -k {self.sock}", "start",
            ],
            capture_output=True, text=True, check=True,
        )
        self.started = True
        out = subprocess.run(
            [
                psql, "-h", "127.0.0.1", "-p", str(self.port), "-U", "postgres",
                "-d", "postgres", "-tAc", "show server_version",
            ],
            capture_output=True, text=True, check=True,
        )
        self.version = out.stdout.strip()

    @property
    def url(self):
        return f"postgres://postgres@127.0.0.1:{self.port}/postgres"

    def residuals(self):
        out = subprocess.run(
            ["pgrep", "-f", f"postgres -D {self.data}"], capture_output=True, text=True
        )
        return [line for line in out.stdout.splitlines() if line.strip()]

    def stop(self):
        if self.started:
            pg_ctl = shutil.which("pg_ctl")
            subprocess.run(
                [pg_ctl, "-D", str(self.data), "-m", "fast", "-w", "stop"],
                capture_output=True, text=True,
            )
            self.started = False
        shutil.rmtree(self.data, ignore_errors=True)
        shutil.rmtree(self.sock, ignore_errors=True)


def main():
    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()
    dirty = bool(
        subprocess.run(
            ["git", "status", "--porcelain"], cwd=str(REPO), capture_output=True, text=True
        ).stdout.strip()
    )

    commands = []

    def cargo(label, args, env_extra=None):
        code, out, err = run(["cargo", *args], env_extra=env_extra)
        passed, failed = test_counts(out, err)
        commands.append(
            {
                "id": label,
                "command": " ".join(args),
                "exit_code": code,
                "passed": passed,
                "failed": failed,
                "tail": (out + err).strip().splitlines()[-5:],
            }
        )
        return code == 0 and failed == 0

    sqlite_ok = cargo(
        "sqlite-contract",
        ["test", "--offline", "-p", "hodei-boards-store"],
    )
    audit_ok = cargo(
        "audit-adapter",
        ["test", "--offline", "-p", "hodei-boards", "--lib", "audit::tests"],
    )
    fmt_code, fmt_out, fmt_err = run(["cargo", "fmt", "--all", "--check"])
    commands.append(
        {
            "id": "fmt-check",
            "command": "fmt --all --check",
            "exit_code": fmt_code,
            "passed": 1 if fmt_code == 0 else 0,
            "failed": 0 if fmt_code == 0 else 1,
            "tail": (fmt_out + fmt_err).strip().splitlines()[-5:],
        }
    )
    fmt_ok = fmt_code == 0

    pg = TempPostgres()
    pg_version = None
    pg_ok = False
    pg_error = None
    residuals_after = []
    try:
        pg.start()
        pg_version = pg.version
        pg_ok = cargo(
            "postgres-contract",
            [
                "test", "--offline", "-p", "hodei-boards-store",
                "--features", "hosted-postgres", "--test", "postgres_contract",
            ],
            env_extra={"HDB22_TEST_DATABASE_URL": pg.url},
        )
    except Exception as exc:  # recorded, never hidden
        pg_error = f"{type(exc).__name__}: {exc}"
    finally:
        pg.stop()
        residuals_after = pg.residuals()

    both_profiles = sqlite_ok and pg_ok

    def status(ok):
        return "PASS" if ok else "FAIL"

    cases = [
        {
            "id": "J1", "ac": "AC1",
            "title": "same operation identity+payload yields one result and a recoverable receipt; different payload rejected",
            "status": status(both_profiles), "diffs": [],
        },
        {
            "id": "J2", "ac": "AC2",
            "title": "source profile declares confirmation point: external remote conditional ref update vs service-managed durable ref with separate publication",
            "status": status(both_profiles), "diffs": [],
        },
        {
            "id": "J3", "ac": "AC3",
            "title": "injected failures at prepare/write/commit/publication boundaries recover as confirmed/failed/indeterminate without duplicated effect or global atomicity claims",
            "status": status(both_profiles), "diffs": [],
        },
        {
            "id": "J4", "ac": "AC4",
            "title": "successor is refused while prior effects are unresolved; after reconciliation it takes the next generation and the previous writer is fenced (single confirmation)",
            "status": status(both_profiles), "diffs": [],
        },
        {
            "id": "J5", "ac": "AC5",
            "title": "projections rebuild from confirmed Git revisions without inventing events; operational receipts keep their own authority with no commit",
            "status": status(both_profiles), "diffs": [],
        },
        {
            "id": "J6", "ac": "AC6",
            "title": "hosted profile persists journal/coordination/requests/receipts in real PostgreSQL; local profile uses SQLite outside the canonical tree with declared local limits",
            "status": status(both_profiles), "diffs": [],
        },
        {
            "id": "J7", "ac": "AC7",
            "title": "audit adapter preserves canonical HRN over 256 chars intact; outbox enqueue stays pending until the owner sink confirms delivery",
            "status": status(sqlite_ok and audit_ok), "diffs": [],
        },
        {
            "id": "J8", "ac": "AC8",
            "title": "audit event links operation identity, verified actor or external declared provenance, source and confirmed commit/ref; crash/redelivery keeps causality and dedupe",
            "status": status(sqlite_ok and audit_ok), "diffs": [],
        },
    ]

    passed_cases = sum(1 for case in cases if case["status"] == "PASS")
    receipt = {
        "task": "HDB-22",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "candidate": {
            "git_head": head,
            "git_dirty_at_run": dirty,
            "cargo_target_dir": os.environ.get("CARGO_TARGET_DIR", "default"),
        },
        "postgres": {
            "version": pg_version,
            "error": pg_error,
            "ephemeral_port": pg.port,
            "stopped": not pg.started,
            "residual_processes": residuals_after,
            "temp_dirs_removed": not pg.data.exists() and not pg.sock.exists(),
        },
        "commands": commands,
        "fmt_check": "PASS" if fmt_ok else "FAIL",
        "summary": {
            "total": len(cases),
            "pass": passed_cases,
            "fail": len(cases) - passed_cases,
        },
        "overall": "PASS" if passed_cases == len(cases) and fmt_ok else "FAIL",
        "cases": cases,
        "limitations": [
            "Local SQLite profile is single-host: no distributed fencing is claimed for it; cross-process fencing is the PostgreSQL profile's row-locked leases.",
            "No atomicity across Git and SQL is claimed: indeterminate states are resolved by reconciliation against observed Git outcomes.",
            "Declaring a commit author is recorded as external-declared provenance, never as a verified IAM principal.",
            "Vendor patches (fallible-iterator, fallible-streaming-iterator, hashlink, unicode-bidi) exist only because the offline cache lacks those .crate files; sources are the cache's extracted copies.",
        ],
    }
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")
    print(
        f"HDB-22 receipt: {receipt['overall']} "
        f"({passed_cases}/{len(cases)} cases, head {head[:12]}, dirty={dirty})"
    )
    print(f"evidence: {EVIDENCE}")
    return 0 if receipt["overall"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
