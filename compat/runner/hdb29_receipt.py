#!/usr/bin/env python3
"""HDB-29 (AG-01) receipt: native claims and explained eligibility.

Runs the claim contract unit suites (core + backlog), the local
integration suite (`claims`: CLI/MCP/API races with real on-disk
mutation fencing), the hosted integration suite (`hosted_claims`:
journal succession, quarantine, verified delegation, gated API),
the regression suites it touches (`api_local`, `workspace`,
`hosted_authorization`, `mcp_stdio`, `planning`, store `contract`),
checks formatting, and writes
`compat/evidence/hdb-29/receipt.json` with a per-AC verdict. No test
result is reported as PASS unless cargo ran it here.

Usage: python3 compat/runner/hdb29_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-29 when reachable, else
<repo>/target).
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
EVIDENCE = REPO / "compat" / "evidence" / "hdb-29" / "receipt.json"

CASES = [
    # Local integration (tests/claims.rs)
    ("cli_claim_race_renew_release_and_stale_generation",
     "AC1/AC3/AC7", "CLI claim race, renew/release, stale generation fenced; assignee does not substitute actor; ready is not free"),
    ("stale_token_never_confirms_a_real_edit_task_mutation",
     "AC1", "stale token never confirms a real edit_task mutation on disk; current holder does"),
    ("expired_lease_plus_indeterminate_quarantines_until_reconciled",
     "AC2", "expired lease + indeterminate operation stays quarantined until explicit reconciliation"),
    ("external_writer_revision_move_is_detected_and_not_fenced",
     "AC6", "external writer moving the canonical revision is detected stale and gains no fencing"),
    ("diamond_impact_deduplicates_and_pending_branch_stays_not_ready",
     "AC4/AC3", "diamond impact counts each dependent once; pending branch is never ready; hidden dependency counted unnamed"),
    ("same_claim_and_eligibility_query_across_cli_mcp_and_api",
     "AC5/AC3", "same eligibility/claim query answered identically by CLI, MCP stdio and local API"),
    # Hosted integration (tests/hosted_claims.rs)
    ("hosted_race_succession_fences_old_token_at_journal_confirmation",
     "AC1", "hosted claim race: successor generation fences old token at the journal confirmation point"),
    ("hosted_expired_lease_with_indeterminate_stays_quarantined_until_reconcile",
     "AC2", "hosted expired lease + indeterminate operation blocks succession until journal reconcile"),
    ("hosted_delegation_verifies_and_never_exceeds_grant_or_authorities",
     "AC7", "verified delegation: executor/delegator/account/action/resource/validity bounded; read-only agent and foreign account refused"),
    ("hosted_eligibility_washes_hidden_dependencies_and_declares_provider",
     "AC3/AC6", "hosted eligibility washes hidden dependency ids/titles; uncomposed provider reports unknown claim state"),
    ("hosted_mcp_tools_share_the_claim_use_cases",
     "AC5", "hosted MCP explain/claim share the journal-backed claim use cases"),
    ("gated_api_eligibility_and_claims_fail_closed_until_composed",
     "AC6/AC3", "gated compat API: eligibility unknown and claims 503 until the hosted claim service is composed; then shared use cases answer"),
    ("live_file_claim_blocks_hosted_claim_without_double_reservation",
     "AC6", "live compatible-file claim blocks a hosted claim: one valid property, no Git+SQL double reservation"),
    # Pure contract (hodei-boards-core claims)
    ("claims::tests::competing_claims_never_hold_valid_property_at_once",
     "AC1", "pure contract: competing claims never hold valid property at once"),
    ("claims::tests::stale_token_never_confirms_after_succession",
     "AC1", "pure contract: stale token never confirms after succession"),
    ("claims::tests::expired_lease_with_unresolved_operations_stays_quarantined",
     "AC2", "pure contract: expired lease with unresolved operations stays quarantined"),
    ("claims::tests::provider_change_never_creates_two_independent_reservations",
     "AC6", "pure contract: provider change reconciles instead of double-reserving"),
    ("claims::tests::moved_revision_blocks_confirmation_without_fencing_the_mover",
     "AC6", "pure contract: moved revision blocks confirmation without fencing the mover"),
    ("claims::tests::delegation_verifies_only_within_grant_and_both_authorities",
     "AC7", "pure contract: delegation verifies only within grant and both authorities"),
    ("claims::tests::compatible_provider_declares_delegation_unsupported",
     "AC7", "pure contract: compatible provider declares delegation unsupported"),
    ("claims::tests::wrong_holder_and_expired_renewal_fail_closed",
     "AC1/AC7", "pure contract: wrong holder and expired renewal fail closed"),
    # File provider + eligibility (hodei-boards-backlog claims)
    ("claims::tests::file_store_race_succession_and_stale_confirmation",
     "AC1", "file store race, succession and stale confirmation"),
    ("claims::tests::expired_lease_plus_indeterminate_stays_quarantined_until_reconciled",
     "AC2", "file store quarantine until reconciliation"),
    ("claims::tests::external_writer_moving_the_revision_is_detected",
     "AC6", "file store external writer detection by revision"),
    ("claims::tests::diamond_impact_counts_each_dependent_once",
     "AC4", "diamond impact deduplicates descendants"),
    ("claims::tests::ready_is_not_free_when_a_holder_is_live",
     "AC3", "ready task with a live holder is not eligible (isReady != free)"),
    ("claims::tests::hidden_dependencies_are_counted_never_named",
     "AC3", "hidden dependencies counted, never named"),
]

SUITES = [
    ("claims_unit", ["cargo", "test", "-p", "hodei-boards-core", "-p", "hodei-boards-backlog", "claims"]),
    ("claims_local", ["cargo", "test", "-p", "hodei-boards", "--test", "claims"]),
    ("claims_hosted", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_claims"]),
    ("api_local", ["cargo", "test", "-p", "hodei-boards", "--test", "api_local"]),
    ("workspace", ["cargo", "test", "-p", "hodei-boards", "--test", "workspace"]),
    ("hosted_authorization", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_authorization"]),
    ("mcp_stdio", ["cargo", "test", "-p", "hodei-boards", "--test", "mcp_stdio"]),
    ("planning", ["cargo", "test", "-p", "hodei-boards", "--test", "planning"]),
    ("store_contract", ["cargo", "test", "-p", "hodei-boards-store", "--test", "contract"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "targets" / "hdb-29"
        if candidate.is_dir():
            return candidate
    return REPO / "target"


def run_cargo(args, env):
    proc = subprocess.run(args, cwd=str(REPO), env=env, capture_output=True, text=True, timeout=1800)
    return proc.returncode, proc.stdout + proc.stderr


def parse_tests(output):
    results = {}
    for line in output.splitlines():
        match = re.match(r"test (\S+) \.\.\. (ok|FAILED)$", line.strip())
        if match:
            results[match.group(1)] = "PASS" if match.group(2) == "ok" else "FAIL"
    return results


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class TempPostgres:
    """Temporary PostgreSQL instance under /tmp on an ephemeral port."""

    def __init__(self):
        self.data = Path(tempfile.mkdtemp(prefix="hdb29-pgdata-"))
        self.sock = Path(tempfile.mkdtemp(prefix="hdb29-pgsock-"))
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
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(target_dir())
    cases = []
    test_results = {}
    commands = []
    exit_codes = {}

    for name, args in SUITES:
        commands.append(" ".join(args))
        code, out = run_cargo(args, env)
        exit_codes[name] = code
        results = parse_tests(out)
        test_results.update(results)
        cases.append({
            "id": f"{name}_suite",
            "ac": "AC5" if name in ("api_local", "workspace", "mcp_stdio", "planning") else "AC1",
            "title": f"suite {name} green ({len(results)} tests parsed)",
            "status": "PASS" if code == 0 and results and all(v == "PASS" for v in results.values()) else "FAIL" if results else "NOT_RUN",
        })

    # PostgreSQL journal profile on a temporary instance (stopped
    # afterwards; residuals recorded, never hidden).
    pg = TempPostgres()
    pg_ok = False
    pg_error = None
    pg_residuals = []
    try:
        pg.start()
        pg_env = dict(env)
        pg_env["HDB29_TEST_DATABASE_URL"] = pg.url
        pg_args = [
            "cargo", "test", "--offline", "-p", "hodei-boards",
            "--features", "hosted-postgres", "--test", "hosted_claims",
            "hosted_claims_on_postgres_journal", "--", "--exact",
        ]
        commands.append(" ".join(pg_args) + "  (HDB29_TEST_DATABASE_URL=<temporary pg>)")
        pg_code, pg_out = run_cargo(pg_args, pg_env)
        exit_codes["claims_postgres"] = pg_code
        pg_results = parse_tests(pg_out)
        test_results.update(pg_results)
        pg_ok = pg_code == 0 and pg_results.get("hosted_claims_on_postgres_journal") == "PASS"
    except Exception as exc:  # recorded, never hidden
        pg_error = f"{type(exc).__name__}: {exc}"
    finally:
        pg_was_started = pg.started
        pg.stop()
        pg_residuals = pg.residuals()
    cases.append({
        "id": "hosted_claims_on_postgres_journal",
        "ac": "AC1/AC2",
        "title": "hosted claims succession + quarantine over the PostgreSQL journal (temporary instance)",
        "status": "PASS" if pg_ok and not pg_residuals else "FAIL" if pg_was_started or pg_ok else "NOT_RUN",
    })

    fmt_args = ["cargo", "fmt", "--all", "--", "--check"]
    commands.append(" ".join(fmt_args))
    fmt_code, _fmt_out = run_cargo(fmt_args, env)
    exit_codes["cargo_fmt_check"] = fmt_code

    for name, ac, title in CASES:
        status = test_results.get(name, "NOT_RUN")
        cases.append({"id": name, "ac": ac, "title": title, "status": status})

    cases.append({
        "id": "cargo_fmt_check",
        "ac": "DoD",
        "title": "cargo fmt --check clean",
        "status": "PASS" if fmt_code == 0 else "FAIL",
    })

    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()
    dirty = subprocess.run(
        ["git", "status", "--porcelain"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()

    acs = {}
    for case in cases:
        for part in case["ac"].split("/"):
            if part.startswith("AC"):
                if part not in acs:
                    acs[part] = case["status"]
                elif acs[part] == "PASS" and case["status"] != "PASS":
                    acs[part] = case["status"]
                elif acs[part] == "NOT_RUN" and case["status"] == "FAIL":
                    acs[part] = "FAIL"
    finished = datetime.now(timezone.utc).isoformat()

    receipt = {
        "task": "HDB-29",
        "milestone": "AG-01",
        "generatedAt": finished,
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "postgres": {
            "version": pg.version,
            "ok": pg_ok,
            "error": pg_error,
            "residualsAfterStop": pg_residuals,
        },
    }
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")

    overall_fail = any(c["status"] != "PASS" for c in cases)
    for case in cases:
        print(f"{case['status']:8} {case['ac']:10} {case['id']}")
    print(f"receipt: {EVIDENCE}")
    print(f"verdicts: {acs}")
    return 1 if overall_fail else 0


if __name__ == "__main__":
    sys.exit(main())
