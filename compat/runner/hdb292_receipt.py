#!/usr/bin/env python3
"""HDB-292 (KUBE-21) receipt: common cut + PITR to an isolated target.

Provisions one ephemeral origin PostgreSQL (`initdb`/`pg_ctl`
under /tmp, `archive_mode=on`, lean `shared_buffers`), runs the
phased cargo suite (`postgres_cut`) that seeds operations, audit
outbox rows and a claim receipt up to a cut revision, then:

1. `CHECKPOINT` + `pg_basebackup -X fetch` (writers paused: no
   cargo phase runs during backup/capture) and captures the
   common cut (confirmed head, `schema_migrations`,
   `pg_current_wal_lsn`) from the paused origin.
2. Advances the fixture Git project (real commit ids) and seeds
   the post-cut operation/audit on the origin; forces WAL
   segment archival (`pg_switch_wal` + checkpoint + poll).
3. Stops the origin (one rehearsal instance running at a time,
   per the memory discipline) and PITR-restores the base backup
   to an isolated destination (own data dir, port, socket dir)
   with `recovery_target_lsn` = the captured cut LSN, measuring
   restore-to-promote time.
4. Cross-checks the restored journal against the cut (audit,
   claim receipt, writer lease, confirmed revision, schema
   history), measures the loss (post-cut rows absent), and runs
   the `verify-restored` cargo phase (positive bound write +
   AC2 discordant refusal on the restored journal).
5. Restarts the origin and re-reads it: the post-cut state must
   be intact, proving the isolated restore never touched it.

Everything is stopped and deleted in `finally`, including on
failure. Loopback trust auth on disposable instances only; no
secrets are printed or written to the receipt.

Usage: python3 compat/runner/hdb292_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory.
"""

import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-292" / "receipt.json"
SRC = "hrn:hodei:boards:global:acme:BacklogSource/hdb292-cut"
REF = "refs/heads/main"


def free_ports(count):
    socks = []
    ports = []
    try:
        for _ in range(count):
            sock = socket.socket()
            sock.bind(("127.0.0.1", 0))
            socks.append(sock)
            ports.append(sock.getsockname()[1])
        return ports
    finally:
        for sock in socks:
            sock.close()


def run(cmd, timeout=300, env=None, cwd=None):
    return subprocess.run(
        [str(c) for c in cmd],
        capture_output=True,
        text=True,
        timeout=timeout,
        env=env or dict(os.environ),
        cwd=str(cwd or REPO),
        stdin=subprocess.DEVNULL,
    )


def checked(cmd, label, timeout=300):
    proc = run(cmd, timeout=timeout)
    if proc.returncode != 0:
        raise RuntimeError(f"{label} failed ({proc.returncode}): {(proc.stdout + proc.stderr)[-1200:]}")
    return proc


def lock_versions():
    text = (REPO / "Cargo.lock").read_text()
    versions = {}
    for crate in ("sqlx", "sqlx-postgres", "rustls"):
        match = re.search(rf'\[\[package\]\]\nname = "{crate}"\nversion = "([^"]+)"', text)
        versions[crate] = match.group(1) if match else None
    return versions


class Instance:
    def __init__(self, root, port, label):
        self.root = Path(root)
        self.data = self.root / "data"
        self.port = port
        self.label = label
        self.started = False
        self.pg_ctl = shutil.which("pg_ctl")
        self.psql = shutil.which("psql")

    def start(self, extra_o=""):
        opts = f"-p {self.port} -h 127.0.0.1 -k {self.root} {extra_o}".strip()
        proc = run(
            [self.pg_ctl, "-D", self.data, "-l", self.root / "pg.log", "-w", "-t", "60",
             "-o", opts, "start"],
            timeout=120,
        )
        if proc.returncode != 0:
            raise RuntimeError(f"{self.label} start failed: {(proc.stdout + proc.stderr)[-1200:]}")
        self.started = True
        self.wait_ready()

    def wait_ready(self, timeout=60):
        deadline = time.time() + timeout
        while time.time() < deadline:
            proc = run(self.psql_args() + ["-tAc", "select 1"], timeout=30)
            if proc.returncode == 0 and proc.stdout.strip() == "1":
                return
            time.sleep(0.5)
        raise RuntimeError(f"{self.label} did not become ready")

    def stop(self):
        if self.started and self.pg_ctl and self.data.exists():
            run([self.pg_ctl, "-D", self.data, "-m", "fast", "-w", "-t", "60", "stop"], timeout=120)
            self.started = False

    def psql_args(self):
        return [self.psql, "-h", "127.0.0.1", "-p", str(self.port), "-U", "postgres",
                "-d", "postgres", "-v", "ON_ERROR_STOP=1"]

    def query(self, sql):
        proc = run(self.psql_args() + ["-tAc", sql], timeout=120)
        if proc.returncode != 0:
            raise RuntimeError(f"{self.label} query failed: {(proc.stdout + proc.stderr)[-800:]}")
        return proc.stdout.strip()

    @property
    def admin_url(self):
        return f"postgres://postgres@127.0.0.1:{self.port}/postgres?sslmode=disable"


def cargo_phase(label, env_extra):
    env = dict(os.environ)
    env.pop("HDB286_TEST_DATABASE_URL", None)
    env.update(env_extra)
    args = ["cargo", "test", "--offline", "-j2", "-p", "hodei-boards-store",
            "--features", "hosted-postgres", "--test", "postgres_cut",
            "postgres_common_cut_phases", "--", "--nocapture", "--test-threads=1"]
    started = time.perf_counter()
    proc = run(args, timeout=1200, env=env)
    elapsed = time.perf_counter() - started
    combined = proc.stdout + proc.stderr
    lines = [line for line in combined.splitlines() if line.startswith("hdb292 ")]
    ok = proc.returncode == 0 and "1 passed" in combined
    return {
        "label": label,
        "command": " ".join(args),
        "exit_code": proc.returncode,
        "seconds": round(elapsed, 3),
        "lines": lines,
        "verdict": "PASS" if ok else "FAIL",
        "output_tail": "\n".join(combined.splitlines()[-14:])[-1200:],
    }


def git(args, cwd):
    proc = run(["git"] + args, cwd=cwd, timeout=120)
    if proc.returncode != 0:
        raise RuntimeError(f"git {args} failed: {(proc.stdout + proc.stderr)[-800:]}")
    return proc.stdout.strip()


def wait_archived(archive_dir, segment, timeout=60):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if (archive_dir / segment).exists():
            return True
        time.sleep(0.5)
    return False


def flush_wal(instance, archive_dir, timeout=60):
    segment = instance.query("SELECT pg_walfile_name(pg_current_wal_lsn())")
    instance.query("SELECT pg_switch_wal()")
    instance.query("CHECKPOINT")
    return wait_archived(archive_dir, segment, timeout=timeout)


def main():
    started = time.perf_counter()
    root = Path(tempfile.mkdtemp(prefix="hdb292-"))
    timings = {}
    phases = []
    origin = target = None
    receipt = {"task": "HDB-292", "generated_at": datetime.now(timezone.utc).isoformat()}
    failure = None
    try:
        for tool in ("initdb", "pg_ctl", "pg_basebackup", "psql", "git"):
            if not shutil.which(tool):
                raise RuntimeError(f"{tool} not found on PATH")
        port_o, port_t = free_ports(2)

        # Fixture project: real Git commits for cut and post-cut.
        project = root / "project"
        project.mkdir()
        git(["init", "-b", "main"], project)
        git(["config", "user.email", "hdb292@example.invalid"], project)
        git(["config", "user.name", "HDB-292 rehearsal"], project)
        (project / "task-cut.md").write_text("# cut revision\n")
        git(["add", "."], project)
        git(["commit", "-m", "feat(fixture): cut revision"], project)
        cut_commit = git(["rev-parse", "HEAD"], project)
        cut_ref = cut_commit
        cut_file = git(["show", f"{cut_commit}:task-cut.md"], project)
        cut_digest = hashlib.sha256((cut_file + "\n").encode()).hexdigest()

        # Origin with WAL archiving to a local archive directory.
        archive_dir = root / "archive"
        archive_dir.mkdir()
        origin = Instance(root / "origin", port_o, "origin")
        origin.root.mkdir(parents=True)
        checked(["initdb", "-D", origin.data, "-U", "postgres", "--auth=trust"], "initdb origin", timeout=300)
        with open(origin.data / "postgresql.conf", "a") as handle:
            handle.write(
                "\nwal_level = 'replica'\n"
                "archive_mode = 'on'\n"
                f"archive_command = 'cp %p {archive_dir}/%f'\n"
                "shared_buffers = '32MB'\n"
            )
        origin.start()
        origin_version = origin.query("SELECT version()")
        origin_server = origin.query("show server_version")

        base_env = {
            "HDB292_TEST_DATABASE_URL": origin.admin_url,
            "HDB292_CUT_COMMIT": cut_commit,
            "HDB292_CUT_REF_VALUE": cut_ref,
        }
        phase_before = cargo_phase("before", dict(base_env, HDB292_PHASE="before"))
        phases.append(phase_before)
        timings["seed_before_cargo_s"] = phase_before["seconds"]
        if phase_before["verdict"] != "PASS":
            raise RuntimeError("before phase failed; see receipt phases")

        # Common cut: writers paused (no phase running), checkpoint,
        # base backup, then capture head + schema + WAL LSN.
        t0 = time.perf_counter()
        origin.query("CHECKPOINT")
        if not flush_wal(origin, archive_dir):
            raise RuntimeError("WAL segment was not archived after checkpoint")
        timings["checkpoint_and_wal_archive_s"] = round(time.perf_counter() - t0, 3)

        backup_dir = root / "basebackup"
        t0 = time.perf_counter()
        checked(
            ["pg_basebackup", "-h", "127.0.0.1", "-p", str(port_o), "-U", "postgres",
             "-D", backup_dir, "-Fp", "-X", "fetch", "--no-sync", "-v"],
            "pg_basebackup", timeout=600,
        )
        timings["basebackup_s"] = round(time.perf_counter() - t0, 3)

        cut_lsn = origin.query("SELECT pg_current_wal_lsn()::text")
        cut_head_rows = origin.query(
            f"SELECT confirmed_commit || '|' || ref_value FROM confirmed_heads "
            f"WHERE source_key = '{SRC}' AND ref_name = '{REF}'"
        )
        schema_rows = origin.query(
            "SELECT version || '|' || name || '|' || checksum FROM schema_migrations ORDER BY version"
        )
        manifest = {
            "source_key": SRC,
            "ref_name": REF,
            "cut_commit": cut_commit,
            "cut_ref_value": cut_ref,
            "cut_lsn": cut_lsn,
            "cut_file_sha256": cut_digest,
            "schema_migrations": schema_rows.splitlines() if schema_rows else [],
            "confirmed_head_row": cut_head_rows,
        }
        (root / "cut-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
        if cut_head_rows != f"{cut_commit}|{cut_ref}":
            raise RuntimeError(f"cut head mismatch: {cut_head_rows!r} != {cut_commit}|{cut_ref}")

        # Project advances and the origin takes post-cut writes.
        (project / "task-cut.md").write_text("# post-cut revision\n")
        git(["add", "."], project)
        git(["commit", "-m", "feat(fixture): post-cut revision"], project)
        post_commit = git(["rev-parse", "HEAD"], project)

        phase_after = cargo_phase(
            "after",
            dict(base_env, HDB292_PHASE="after", HDB292_POST_COMMIT=post_commit,
                 HDB292_POST_REF_VALUE=post_commit),
        )
        phases.append(phase_after)
        timings["seed_after_cargo_s"] = phase_after["seconds"]
        if phase_after["verdict"] != "PASS":
            raise RuntimeError("after phase failed; see receipt phases")

        t0 = time.perf_counter()
        if not flush_wal(origin, archive_dir):
            raise RuntimeError("post-cut WAL segment was not archived")
        timings["post_cut_wal_archive_s"] = round(time.perf_counter() - t0, 3)

        origin_ops = origin.query(
            "SELECT idempotency_key FROM operations ORDER BY idempotency_key"
        ).splitlines()
        origin_counts = {
            "operations": int(origin.query("SELECT count(*) FROM operations")),
            "audit_outbox": int(origin.query("SELECT count(*) FROM audit_outbox")),
        }
        origin.stop()

        # PITR to the isolated destination at the captured cut LSN.
        target = Instance(root / "target", port_t, "target")
        target.root.mkdir(parents=True)
        shutil.copytree(backup_dir, target.data)
        (target.data / "recovery.signal").write_text("")
        with open(target.data / "postgresql.auto.conf", "a") as handle:
            handle.write(
                f"\nrestore_command = 'cp {archive_dir}/%f %p'\n"
                f"recovery_target_lsn = '{cut_lsn}'\n"
                "recovery_target_timeline = 'latest'\n"
                "recovery_target_action = 'promote'\n"
                "archive_mode = 'off'\n"
                "shared_buffers = '32MB'\n"
                f"port = '{port_t}'\n"
                f"unix_socket_directories = '{target.root}'\n"
                "listen_addresses = '127.0.0.1'\n"
            )
        t0 = time.perf_counter()
        target.start()
        deadline = time.time() + 120
        while time.time() < deadline:
            if target.query("SELECT pg_is_in_recovery()") == "f":
                break
            time.sleep(0.5)
        else:
            raise RuntimeError("target did not promote within 120s")
        timings["restore_to_promote_s"] = round(time.perf_counter() - t0, 3)
        target_server = target.query("show server_version")

        target_ops = target.query(
            "SELECT idempotency_key FROM operations ORDER BY idempotency_key"
        ).splitlines()
        target_counts = {
            "operations": int(target.query("SELECT count(*) FROM operations")),
            "audit_outbox": int(target.query("SELECT count(*) FROM audit_outbox")),
        }
        cross = {
            "target_head": target.query(
                f"SELECT confirmed_commit || '|' || ref_value FROM confirmed_heads "
                f"WHERE source_key = '{SRC}' AND ref_name = '{REF}'"
            ),
            "target_schema_rows": target.query(
                "SELECT version || '|' || name || '|' || checksum FROM schema_migrations ORDER BY version"
            ),
            "target_lease": target.query(
                f"SELECT writer_id || '|' || generation FROM writer_leases "
                f"WHERE source_key = '{SRC}' AND ref_name = '{REF}'"
            ),
            "target_claim_receipt": target.query(
                "SELECT kind || '|' || detail FROM operational_receipts WHERE idempotency_key = 'claim-cut'"
            ),
            "target_audit_ids": target.query(
                "SELECT event_id FROM audit_outbox ORDER BY event_id"
            ).splitlines(),
            "target_disc_ordant_pre_count": int(target.query(
                "SELECT count(*) FROM operations WHERE idempotency_key = 'op-discordant-pre'"
            )),
        }
        cross_ok = (
            cross["target_head"] == f"{cut_commit}|{cut_ref}"
            and cross["target_schema_rows"] == schema_rows
            and cross["target_lease"] == "writer-a|1"
            and cross["target_claim_receipt"] == "writer-claim|writer-a generation 1 at cut"
            and "op-after-cut" not in target_ops
            and "audit-after-cut" not in cross["target_audit_ids"]
            and cross["target_disc_ordant_pre_count"] == 0
        )
        present_at_cut = sorted(set(target_ops) & {"op-before-cut", "op-cut", "op-bound-ok"})
        loss = {
            "operations_absent_in_restored": sorted(set(origin_ops) - set(target_ops)),
            "audit_absent_in_restored": sorted(
                {"audit-before-cut", "audit-cut", "audit-bound-ok", "audit-after-cut"}
                - set(cross["target_audit_ids"])
            ),
            "origin_counts_after_post_cut": origin_counts,
            "restored_counts_at_cut": target_counts,
            "measured_loss": (
                "post-cut operation op-after-cut and its audit row audit-after-cut "
                "are absent at the cut LSN; every pre-cut/bound row is present"
                if cross_ok else "see cross fields"
            ),
        }

        # Restored project files at the cut revision (separate tree).
        restored_project = root / "restored-project"
        restored_project.mkdir()
        import io, tarfile
        proc = subprocess.run(["git", "archive", cut_commit], cwd=str(project),
                              capture_output=True, timeout=120)
        with tarfile.open(fileobj=io.BytesIO(proc.stdout)) as tar:
            tar.extractall(restored_project)
        restored_digest = hashlib.sha256(
            (restored_project / "task-cut.md").read_bytes()
        ).hexdigest()
        files_ok = restored_digest == hashlib.sha256((cut_file + "\n").encode()).hexdigest()

        phase_verify = cargo_phase(
            "verify-restored",
            {
                "HDB292_TEST_DATABASE_URL": target.admin_url,
                "HDB292_PHASE": "verify-restored",
                "HDB292_CUT_COMMIT": cut_commit,
                "HDB292_CUT_REF_VALUE": cut_ref,
                "HDB292_POST_COMMIT": post_commit,
                "HDB292_POST_REF_VALUE": post_commit,
            },
        )
        phases.append(phase_verify)
        timings["verify_restored_cargo_s"] = phase_verify["seconds"]

        # Origin untouched: restart it and re-read the post-cut state.
        t0 = time.perf_counter()
        origin.start()
        origin_head_after = origin.query(
            f"SELECT confirmed_commit FROM confirmed_heads WHERE source_key = '{SRC}' AND ref_name = '{REF}'"
        )
        origin_after_present = origin.query(
            "SELECT count(*) FROM operations WHERE idempotency_key = 'op-after-cut'"
        )
        timings["origin_restart_check_s"] = round(time.perf_counter() - t0, 3)
        origin_untouched = origin_head_after == post_commit and origin_after_present == "1"

        ac2_lines = [line for phase in phases for line in phase["lines"] if "ac2" in line or "discordant" in line]
        receipt.update({
            "head": run(["git", "rev-parse", "HEAD"]).stdout.strip(),
            "versions": {
                "postgresql_origin": origin_server,
                "postgresql_target": target_server,
                "postgresql_origin_version": origin_version,
                "pg_basebackup": run(["pg_basebackup", "--version"]).stdout.strip(),
                "git": run(["git", "--version"]).stdout.strip(),
                "crates": lock_versions(),
            },
            "cut_manifest": manifest,
            "post_commit": post_commit,
            "phases": phases,
            "cross_check": cross,
            "present_at_cut": present_at_cut,
            "loss": loss,
            "files_at_cut_digest_match": files_ok,
            "origin_untouched_after_restore": origin_untouched,
            "ac2_evidence_lines": ac2_lines,
            "timings_seconds": timings,
            "limits": [
                "NOT_RUN: continuous WAL archiving over wall-clock time beyond forced pg_switch_wal+CHECKPOINT segment flushes (archive_mode=on is configured and used by restore_command)",
                "OUTSIDE_CUT_DECLARED: serve-team in-memory registry (HDB-281) is not in the PostgreSQL journal yet, so the common cut does not cover it (see deploy/postgres/README.md)",
                "NOT_RUN: verified-TLS live phase (covered by HDB-286); this rehearsal uses loopback trust on disposable instances",
            ],
        })
        ac1_ok = (
            cross_ok and files_ok and origin_untouched
            and phase_verify["verdict"] == "PASS"
            and set(loss["operations_absent_in_restored"]) == {"op-after-cut"}
            and set(loss["audit_absent_in_restored"]) == {"audit-after-cut"}
            and len(present_at_cut) == 3
        )
        ac2_ok = (
            phase_before["verdict"] == "PASS"
            and phase_verify["verdict"] == "PASS"
            and any("ac2-pre revision-discordant" in line for line in ac2_lines)
            and any("ac2-pre schema-discordant" in line for line in ac2_lines)
            and cross["target_disc_ordant_pre_count"] == 0
        )
        receipt["acceptance"] = {
            "AC1_pitr_isolated_cross_check_times_and_measured_loss": {
                "verdict": "PASS" if ac1_ok else "FAIL",
                "evidence": "basebackup + recovery_target_lsn restore to isolated port/dir, cross-check audit/claims/revision/schema, measured loss in loss field, timings in timings_seconds",
            },
            "AC2_discordant_revision_blocks_writers": {
                "verdict": "PASS" if ac2_ok else "FAIL",
                "evidence": "RevisionDiscordant/SchemaNotReady write refusals with no partial row on origin before phase and on restored journal in verify-restored phase",
            },
            "origin_untouched": {"verdict": "PASS" if origin_untouched else "FAIL"},
        }
        receipt["success"] = bool(ac1_ok and ac2_ok)
    except Exception as error:  # noqa: BLE001 - receipt must record the failure
        failure = f"{type(error).__name__}: {error}"
        receipt["failure"] = failure
        receipt["phases"] = phases
        receipt["timings_seconds"] = timings
        receipt["success"] = False
        receipt.setdefault("acceptance", {
            "AC1_pitr_isolated_cross_check_times_and_measured_loss": {"verdict": "FAIL"},
            "AC2_discordant_revision_blocks_writers": {"verdict": "FAIL"},
        })
    finally:
        for instance in (target, origin):
            if instance is not None:
                try:
                    instance.stop()
                except Exception:  # noqa: BLE001
                    pass
        shutil.rmtree(root, ignore_errors=True)

    receipt["total_seconds"] = round(time.perf_counter() - started, 3)
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")
    print(f"wrote {EVIDENCE}")
    print(json.dumps(receipt.get("acceptance", {}), indent=2, ensure_ascii=False))
    if failure:
        print(f"FAILURE: {failure}")
    return 0 if receipt.get("success") else 1


if __name__ == "__main__":
    sys.exit(main())
