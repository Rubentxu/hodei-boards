#!/usr/bin/env python3
"""HDB-45 (A03) receipt: cross-harness claim adoption and fencing.

Runs the new cross-harness journeys (`cross_harness_claims`: real
CLI processes racing one on-disk claim, two file-store instances
over the same backlog, and two hosted claim services over the same
operation journal), the regression suites HDB-29 already established
(`claims`, `hosted_claims`, pure/file claim units, store contract),
the hosted PostgreSQL journal journey on a temporary instance, and
formatting. Writes `compat/evidence/hdb-45/receipt.json` with a
per-AC verdict. No test result is reported as PASS unless cargo ran
it here; the PostgreSQL leg is NOT_RUN when no local cluster can be
started.

Usage: python3 compat/runner/hdb45_receipt.py
Environment: CARGO_TARGET_DIR and TMPDIR are honoured when set.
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
EVIDENCE = REPO / "compat" / "evidence" / "hdb-45" / "receipt.json"

CASES = [
    ("cli_processes_race_exactly_one_claim_wins",
     "AC1", "ocho procesos CLI reclaman la misma tarea a la vez: gana exactamente uno (generación 1)"),
    ("concurrent_hosted_instances_exactly_one_claim_wins",
     "AC1", "dos instancias alojadas reclaman un scope vacío a la vez: gana exactamente una"),
    ("second_hosted_instance_cannot_steal_live_lease_unknown_expiry",
     "AC1/AC3", "una segunda instancia alojada no roba una lease viva cuya expiración no puede probar; el mismo principal adopta la generación"),
    ("stale_registry_key_cannot_steal_successor_lease",
     "AC1", "una clave obsoleta del registro no roba la lease viva del sucesor (secuencia secuencial entre instancias)"),
    ("hosted_processes_race_exactly_one_claim_wins",
     "AC1", "dos procesos del sistema reclaman el mismo scope alojado vacío a la vez sobre el mismo sqlite compartido (8 rondas): gana exactamente uno"),
    ("durable_expiry_and_renewal_survive_holder_crash",
     "AC1/AC3", "la expiración durable y su renovación sobreviven a la caída del titular: una instancia fresca contiende antes y sucede después de expirar"),
    ("live_cli_file_claim_blocks_hosted_instance",
     "AC1", "claim de fichero vivo de un proceso CLI bloquea el claim alojado sobre el mismo backlog"),
    ("expiry_succession_other_instance_fences_predecessor",
     "AC2", "sucesión por expiración desde otra instancia: el token viejo no confirma ni renueva en ningún harness"),
    ("stale_token_fenced_across_hosted_instances",
     "AC2", "tras sucesión legítima vía instancia B, el token de A queda cercado en A y en el journal"),
    ("mutex_timeout_never_releases_live_holder",
     "AC3", "timeout del mutex de claim con titular vivo dentro de la confirmación: no libera ni consume generación"),
    ("same_actor_new_instance_adopts_claim_and_live_operation",
     "AC3/AC4", "recuperación local: mismo actor en instancia nueva adopta generación y operación viva sin duplicar"),
    ("hosted_recovery_adopts_operation_without_duplicating_effects",
     "AC3/AC4", "recuperación alojada: la operación indeterminada se adopta por identidad, se reconcilia una vez y no se duplica"),
]

SUITES = [
    ("claims_unit", ["cargo", "test", "-p", "hodei-boards-core", "-p", "hodei-boards-backlog", "claims"]),
    ("claims_local", ["cargo", "test", "-p", "hodei-boards", "--test", "claims"]),
    ("claims_hosted", ["cargo", "test", "-p", "hodei-boards", "--test", "hosted_claims"]),
    ("cross_harness_claims", ["cargo", "test", "-p", "hodei-boards", "--test", "cross_harness_claims"]),
    ("store_contract", ["cargo", "test", "-p", "hodei-boards-store", "--test", "contract"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "targets" / "hdb-45"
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
    """Temporary PostgreSQL instance under TMPDIR on an ephemeral port."""

    def __init__(self):
        self.data = Path(tempfile.mkdtemp(prefix="hdb45-pgdata-"))
        self.sock = Path(tempfile.mkdtemp(prefix="hdb45-pgsock-"))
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
            "ac": "AC5",
            "title": f"suite {name} green ({len(results)} tests parsed)",
            "status": "PASS" if code == 0 and results and all(v == "PASS" for v in results.values()) else "FAIL" if results else "NOT_RUN",
        })

    # PostgreSQL journal profile on a temporary instance (stopped
    # afterwards; residuals recorded, never hidden). Without a
    # runnable local cluster this leg is NOT_RUN, never PASS.
    pg = TempPostgres()
    pg_ok = False
    pg_error = None
    pg_residuals = []
    pg_was_started = False
    try:
        pg.start()
        pg_was_started = pg.started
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
        pg_was_started = pg_was_started or pg.started
        pg.stop()
        pg_residuals = pg.residuals()
    cases.append({
        "id": "hosted_claims_on_postgres_journal",
        "ac": "AC5",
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
        "task": "HDB-45",
        "milestone": "A03",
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
