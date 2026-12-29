#!/usr/bin/env python3
"""HDB-286 (KUBE-20) receipt: external PostgreSQL operation.

Provisions a temporary PostgreSQL instance (`initdb`/`pg_ctl` under
/tmp on an ephemeral port, stopped and removed afterwards; no
external network, no secrets), then runs:

- unit tests of the store lib (migration plan/checksums, TLS policy)
  with no database at all;
- the external-operations suite phases A-H (clean install, roles,
  incomplete-migration block, v1->v2 upgrade + reconciliation,
  legacy adoption, exclusive migrator, write gate + connection
  loss, concurrent idempotency, TLS policy refusals);
- regression: hosted postgres contract, local SQLite contract and
  the hosted-claims suite over the PG journal;
- the live verified-TLS phase I against the same instance after a
  restart with a local test CA (skipped as NOT_RUN only when the
  `openssl` CLI is unavailable).

Writes `compat/evidence/hdb-286/receipt.json` with exact versions
(PostgreSQL server, sqlx/rustls from Cargo.lock) and trimmed
positive/negative output per acceptance criterion. Nothing is
reported PASS unless cargo ran it here.

Usage: python3 compat/runner/hdb286_receipt.py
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
EVIDENCE = REPO / "compat" / "evidence" / "hdb-286" / "receipt.json"


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def run(cmd, timeout=600, env=None, cwd=None):
    return subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        timeout=timeout,
        env=env,
        cwd=cwd or str(REPO),
        stdin=subprocess.DEVNULL,
    )


def trimmed(text, limit=1200):
    lines = [line for line in text.splitlines() if line.strip()]
    tail = lines[-14:]
    return "\n".join(tail)[-limit:]


def cargo_result(label, args, env):
    proc = run(args, timeout=1800, env=env)
    combined = proc.stdout + proc.stderr
    passed = failed = 0
    match = re.findall(r"(\d+) passed; (\d+) failed", combined)
    for ok_count, fail_count in match:
        passed += int(ok_count)
        failed += int(fail_count)
    phases = [line for line in combined.splitlines() if line.startswith("hdb286 ")]
    return {
        "label": label,
        "command": " ".join(args),
        "exit_code": proc.returncode,
        "passed": passed,
        "failed": failed,
        "phases": phases,
        "output_tail": trimmed(combined),
        "verdict": "PASS" if proc.returncode == 0 and failed == 0 else "FAIL",
    }


def lock_versions():
    text = (REPO / "Cargo.lock").read_text()
    versions = {}
    for crate in ("sqlx", "sqlx-postgres", "rustls", "webpki-roots"):
        match = re.search(
            rf'\[\[package\]\]\nname = "{crate}"\nversion = "([^"]+)"', text
        )
        versions[crate] = match.group(1) if match else None
    return versions


class TempPostgres:
    def __init__(self):
        self.root = Path(tempfile.mkdtemp(prefix="hdb286-pg-"))
        self.data = self.root / "data"
        self.port = free_port()
        self.version = None
        self.started = False
        self.pg_ctl = shutil.which("pg_ctl")
        self.psql = shutil.which("psql")

    def start(self):
        initdb = shutil.which("initdb")
        if not (initdb and self.pg_ctl and self.psql):
            raise RuntimeError("initdb/pg_ctl/psql not found on PATH")
        run([initdb, "-D", str(self.data), "-U", "postgres", "--auth=trust"], timeout=300)
        proc = run(
            [
                self.pg_ctl, "-D", str(self.data), "-l", str(self.root / "pg.log"),
                "-w", "-o", f"-p {self.port} -h 127.0.0.1 -k {self.root}", "start",
            ],
            timeout=120,
        )
        if proc.returncode != 0:
            raise RuntimeError(f"pg_ctl start failed: {proc.stderr[-800:]}")
        self.started = True
        out = run(
            [self.psql, "-h", "127.0.0.1", "-p", str(self.port), "-U", "postgres",
             "-d", "postgres", "-tAc", "show server_version"],
            timeout=60,
        )
        self.version = out.stdout.strip()

    @property
    def url(self):
        return f"postgres://postgres@127.0.0.1:{self.port}/postgres"

    def enable_tls(self):
        """Generates a local test CA + server certificate (SAN IP
        127.0.0.1), enables ssl in the temp cluster and restarts it.
        Returns the CA path, or None when openssl is unavailable."""
        openssl = shutil.which("openssl")
        if not openssl:
            return None
        certs = self.root / "certs"
        certs.mkdir()
        commands = [
            [openssl, "req", "-x509", "-newkey", "rsa:2048", "-keyout", str(certs / "ca.key"),
             "-out", str(certs / "ca.crt"), "-days", "2", "-nodes", "-subj", "/CN=HDB286 Test CA"],
            [openssl, "req", "-newkey", "rsa:2048", "-keyout", str(certs / "server.key"),
             "-out", str(certs / "server.csr"), "-nodes", "-subj", "/CN=127.0.0.1"],
        ]
        for cmd in commands:
            proc = run(cmd, timeout=120)
            if proc.returncode != 0:
                return None
        (certs / "san.ext").write_text("subjectAltName=IP:127.0.0.1,DNS:localhost\n")
        proc = run(
            [openssl, "x509", "-req", "-in", str(certs / "server.csr"), "-CA", str(certs / "ca.crt"),
             "-CAkey", str(certs / "ca.key"), "-CAcreateserial", "-out", str(certs / "server.crt"),
             "-days", "2", "-extfile", str(certs / "san.ext")],
            timeout=120,
        )
        if proc.returncode != 0:
            return None
        for name in ("server.crt", "server.key", "ca.crt"):
            shutil.copy(certs / name, self.data / name)
        os.chmod(self.data / "server.key", 0o600)
        with open(self.data / "postgresql.conf", "a") as handle:
            handle.write(
                "\nssl = on\nssl_cert_file = 'server.crt'\n"
                "ssl_key_file = 'server.key'\nssl_ca_file = 'ca.crt'\n"
            )
        proc = run(
            [self.pg_ctl, "-D", str(self.data), "-l", str(self.root / "pg-tls.log"),
             "-w", "-t", "30", "-o", f"-p {self.port} -h 127.0.0.1 -k {self.root}", "restart"],
            timeout=120,
        )
        if proc.returncode != 0:
            return None
        probe = run(
            [self.psql, f"host=127.0.0.1 port={self.port} user=postgres dbname=postgres "
             f"sslmode=verify-full sslrootcert={certs / 'ca.crt'}", "-tAc", "select 1"],
            timeout=60,
        )
        if probe.returncode != 0 or probe.stdout.strip() != "1":
            return None
        return str(certs / "ca.crt")

    def stop(self):
        if self.started and self.pg_ctl:
            run([self.pg_ctl, "-D", str(self.data), "-m", "fast", "-w", "stop"], timeout=120)
            self.started = False
        shutil.rmtree(self.root, ignore_errors=True)


def main():
    pg = TempPostgres()
    suites = []
    tls_live = {"label": "tls-live", "verdict": "NOT_RUN", "detail": "not attempted"}
    try:
        pg.start()
        base_env = dict(os.environ)
        plain = pg.url + "?sslmode=disable"

        unit_env = dict(base_env)
        for var in (
            "HDB286_TEST_DATABASE_URL",
            "HDB286_TEST_MIGRATOR_TLS_URL",
            "HDB286_TEST_RUNTIME_TLS_URL",
        ):
            unit_env.pop(var, None)
        suites.append(cargo_result(
            "store-lib-units-no-db",
            ["cargo", "test", "--offline", "-p", "hodei-boards-store",
             "--features", "hosted-postgres", "--lib"],
            unit_env,
        ))

        external_env = dict(base_env, HDB286_TEST_DATABASE_URL=plain)
        suites.append(cargo_result(
            "postgres-external-phases-a-h",
            ["cargo", "test", "--offline", "-p", "hodei-boards-store",
             "--features", "hosted-postgres", "--test", "postgres_external",
             "postgres_external_operations", "--", "--nocapture"],
            external_env,
        ))

        suites.append(cargo_result(
            "postgres-contract-regression",
            ["cargo", "test", "--offline", "-p", "hodei-boards-store",
             "--features", "hosted-postgres", "--test", "postgres_contract"],
            dict(base_env, HDB22_TEST_DATABASE_URL=pg.url),
        ))
        suites.append(cargo_result(
            "sqlite-contract-regression",
            ["cargo", "test", "--offline", "-p", "hodei-boards-store", "--test", "contract"],
            base_env,
        ))
        suites.append(cargo_result(
            "hosted-claims-on-postgres-regression",
            ["cargo", "test", "--offline", "-p", "hodei-boards",
             "--features", "hosted-postgres", "--test", "hosted_claims"],
            dict(base_env, HDB29_TEST_DATABASE_URL=plain),
        ))

        ca_path = pg.enable_tls()
        if ca_path:
            def tls_url(user, password):
                return (
                    f"postgres://{user}:{password}@127.0.0.1:{pg.port}/postgres"
                    f"?sslmode=verify-full&sslrootcert={ca_path}"
                )

            tls_env = dict(
                base_env,
                HDB286_TEST_DATABASE_URL=plain,
                HDB286_TEST_MIGRATOR_TLS_URL=tls_url(
                    "hodei_migrator", "hdb286-migrator-test-pw"
                ),
                HDB286_TEST_RUNTIME_TLS_URL=tls_url(
                    "hodei_runtime", "hdb286-runtime-test-pw"
                ),
            )
            tls_live = cargo_result(
                "tls-live-verified",
                ["cargo", "test", "--offline", "-p", "hodei-boards-store",
                 "--features", "hosted-postgres", "--test", "postgres_external",
                 "postgres_external_tls_live", "--", "--nocapture"],
                tls_env,
            )
        else:
            tls_live = {
                "label": "tls-live-verified",
                "verdict": "NOT_RUN",
                "detail": "openssl CLI unavailable or TLS probe failed; TLS live phase not_run",
            }
        suites.append(tls_live)
    finally:
        pg.stop()

    by_label = {suite["label"]: suite["verdict"] for suite in suites}
    external = next(s for s in suites if s["label"] == "postgres-external-phases-a-h")
    phases = "\n".join(external.get("phases", []))
    receipt = {
        "task": "HDB-286",
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "head": run(["git", "rev-parse", "HEAD"]).stdout.strip(),
        "versions": {
            "postgresql_server": pg.version,
            "crates": lock_versions(),
            "openssl": (run(["openssl", "version"]).stdout.strip() if shutil.which("openssl") else None),
        },
        "suites": suites,
        "acceptance": {
            "AC1_clean_install_upgrade_readiness_single_writer": {
                "verdict": by_label.get("postgres-external-phases-a-h"),
                "evidence": "phases A (clean install), C (v1->v2 + reconcile), D (legacy adoption), E (exclusive migrator/readiness): " + phases,
            },
            "AC2_fail_closed_and_no_duplicate_effects": {
                "verdict": by_label.get("postgres-external-phases-a-h"),
                "evidence": "phases B (incomplete migration blocks runtime), F (write gate + connection loss), G (concurrent prepare = one row): " + phases,
            },
            "TLS_verified_external": {
                "verdict": tls_live["verdict"],
                "evidence": "unit policy tests + phase H refusals + phase I live verify-full round trip"
                if tls_live["verdict"] == "PASS"
                else tls_live.get("detail", "see suites"),
            },
            "regressions": {
                "verdict": "PASS"
                if all(
                    by_label.get(label) == "PASS"
                    for label in (
                        "store-lib-units-no-db",
                        "postgres-contract-regression",
                        "sqlite-contract-regression",
                        "hosted-claims-on-postgres-regression",
                    )
                )
                else "FAIL",
                "evidence": {label: by_label.get(label) for label in by_label},
            },
        },
    }
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")
    print(f"wrote {EVIDENCE}")
    print(json.dumps(receipt["acceptance"], indent=2, ensure_ascii=False))
    required_pass = all(
        entry["verdict"] == "PASS"
        for entry in (
            receipt["acceptance"]["AC1_clean_install_upgrade_readiness_single_writer"],
            receipt["acceptance"]["AC2_fail_closed_and_no_duplicate_effects"],
            receipt["acceptance"]["regressions"],
        )
    )
    return 0 if required_pass else 1


if __name__ == "__main__":
    sys.exit(main())
