#!/usr/bin/env python3
"""Maintenance Job payload for the HDB-299 volume backup/restore exercise.

Stdlib only (the python:3.12-slim maintenance image carries no
``cryptography`` module): tar via :mod:`tarfile`, per-file SHA-256
manifest like ``packaging/backup.sh``, and a consistent SQLite copy
via the :mod:`sqlite3` backup API. Encryption is NOT done here: the
exercise host extracts the tar (``backup`` mode leaves it in the
scratch emptyDir; the runner streams it out with ``kubectl exec``),
verifies the manifest on the host and encrypts with an ephemeral
AES-256-GCM key (host ``cryptography``). See README.md in this
directory for the full procedure and the honest boundaries.

Modes:
  backup         stage /data (backlog/ + operational state), build
                 MANIFEST.json, tar.gz into /scratch/backup.tar.gz,
                 print BACKUP_READY, then wait for /scratch/.release
                 (the runner touches it after extracting and
                 verifying the tar on the host) and exit 0.
  restore        wait for /scratch/.incoming-ready (the runner has
                 streamed the tar into /scratch/incoming.tar.gz via
                 exec stdin), verify its SHA-256 against
                 --expected-sha256, refuse a non-empty destination,
                 unpack to a staging dir, re-verify the manifest and
                 the SQLite integrity_check, and only then install
                 backlog/ + .hodei-boards/ into /data.
  inspect        print INSPECT_READY with a JSON dump (file hashes
                 and journal table digests) in /scratch/inspect.json,
                 wait for /scratch/.release, exit 0. Read-only.
  seed-sentinel  write /data/SENTINEL.txt (occupied-destination
                 negative in the exercise); exit 0 immediately.

Exit codes: 0 ok, 1 rejected (corrupt copy or occupied destination;
nothing was installed), 2 usage/IO error.
"""

import argparse
import hashlib
import json
import os
import shutil
import sqlite3
import sys
import tarfile
import time
from pathlib import Path

DB_REL = Path(".hodei-boards") / "operational-state" / "execution.db"


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def announce(line):
    print(line, flush=True)


def wait_for(marker, timeout_s, what):
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        if marker.is_file():
            return True
        if (marker.parent / ".abort").is_file():
            announce(f"ABORTED waiting for {what}")
            return False
        time.sleep(0.5)
    announce(f"TIMEOUT waiting for {what} ({timeout_s}s)")
    return False


def ignore_mutex_and_sidecars(_dirpath, names):
    ignored = []
    for name in names:
        if name.endswith(".mutex"):
            ignored.append(name)
        elif name in ("execution.db-wal", "execution.db-shm"):
            ignored.append(name)
    return ignored


def consistent_db_copy(src_db, dst_db):
    """Consistent copy even when src is read-only mounted WAL.

    A read-only open of a WAL database cannot build its -shm index on
    a read-only mount, so the trio (db/-wal/-shm) is first copied raw
    to the writable scratch, the copy is opened read-write (which
    recovers and checkpoints the WAL), and the final file is produced
    with the backup API from that recovered copy. The writer is
    stopped, so the raw trio is quiescent.
    """
    src_db = Path(src_db)
    dst_db = Path(dst_db)
    dst_db.parent.mkdir(parents=True, exist_ok=True)
    tmpdir = dst_db.parent / "consistency-copy"
    if tmpdir.exists():
        shutil.rmtree(tmpdir)
    tmpdir.mkdir(parents=True)
    try:
        for suffix in ("", "-wal", "-shm"):
            candidate = Path(str(src_db) + suffix)
            if candidate.is_file():
                shutil.copyfile(candidate, tmpdir / f"execution.db{suffix}")
        copy_db = tmpdir / "execution.db"
        copy_db.chmod(0o600)
        if dst_db.exists():
            dst_db.unlink()
        src = sqlite3.connect(str(copy_db))
        try:
            src.execute("PRAGMA wal_checkpoint(TRUNCATE)")
            dst = sqlite3.connect(str(dst_db))
            try:
                src.backup(dst)
            finally:
                dst.close()
        finally:
            src.close()
    finally:
        shutil.rmtree(tmpdir, ignore_errors=True)


def open_db_copy(db_path, workdir=None):
    """Open a possibly-WAL database read-only; on failure open a
    writable raw copy (db/-wal/-shm) in a temp dir instead. Caller
    closes the connection; temp dir cleanup is best-effort."""
    db_path = Path(db_path)
    try:
        conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
        # Force the WAL index build now: a read-only WAL open may only
        # fail at first query time (no -shm writable on a ro mount).
        conn.execute("SELECT count(*) FROM sqlite_master").fetchone()
        return conn
    except sqlite3.Error:
        import tempfile

        tmpdir = Path(workdir) if workdir else Path(tempfile.mkdtemp(prefix="dbcopy-"))
        tmpdir.mkdir(parents=True, exist_ok=True)
        for suffix in ("", "-wal", "-shm"):
            candidate = Path(str(db_path) + suffix)
            if candidate.is_file():
                shutil.copyfile(candidate, tmpdir / f"execution.db{suffix}")
        copy_db = tmpdir / "execution.db"
        copy_db.chmod(0o600)
        return sqlite3.connect(str(copy_db))


def stage_project(src, stage):
    """Copy the durable project tree from src into stage (no mutex dirs,
    no SQLite sidecars; execution.db via the backup API)."""
    src = Path(src)
    stage = Path(stage)
    if not (src / "backlog" / "config.yml").is_file():
        raise SystemExit(f"no Hodei Boards project at {src} (missing backlog/config.yml)")
    shutil.copytree(src / "backlog", stage / "backlog", ignore=ignore_mutex_and_sidecars)
    ops_src = src / ".hodei-boards"
    if ops_src.is_dir():
        shutil.copytree(
            ops_src, stage / ".hodei-boards", ignore=ignore_mutex_and_sidecars
        )
        src_db = src / DB_REL
        dst_db = stage / DB_REL
        if src_db.is_file():
            for suffix in ("", "-wal", "-shm"):
                candidate = Path(str(dst_db) + suffix)
                if candidate.exists():
                    candidate.unlink()
            dst_db.parent.mkdir(parents=True, exist_ok=True)
            consistent_db_copy(src_db, dst_db)
    else:
        (stage / ".hodei-boards").mkdir(parents=True, exist_ok=True)


def build_manifest(stage):
    stage = Path(stage)
    files = []
    for dirpath, dirnames, filenames in os.walk(stage):
        dirnames.sort()
        for name in sorted(filenames):
            path = Path(dirpath) / name
            rel = path.relative_to(stage).as_posix()
            files.append(
                {
                    "path": rel,
                    "sha256": sha256_file(path),
                    "bytes": path.stat().st_size,
                }
            )
    manifest = {
        "tool": "hodei-boards deploy/backup-job/volume_job.py (HDB-299)",
        "contents": [
            "backlog/ (canonical source + .evidence/ + .locks/ claims + .proposals/)",
            ".hodei-boards/operational-state/ (journal, execution receipts, audit outbox, writer leases, projections)",
        ],
        "excludes": [
            "rebuildable task-read cache (lives outside the volume)",
            "transient claim mutex directories (*.mutex)",
            "SQLite WAL/SHM sidecars (execution.db is a consistent backup-API copy)",
        ],
        "files": files,
    }
    (stage / "MANIFEST.json").write_text(
        json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    return manifest


def verify_manifest(stage):
    stage = Path(stage)
    manifest_path = stage / "MANIFEST.json"
    if not manifest_path.is_file():
        raise ValueError("tar has no MANIFEST.json (not a volume_job.py backup)")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    for entry in manifest["files"]:
        path = stage / entry["path"]
        if not path.is_file():
            raise ValueError(f"manifest file missing: {entry['path']}")
        if sha256_file(path) != entry["sha256"]:
            raise ValueError(f"SHA-256 mismatch: {entry['path']}")
    return manifest


def sqlite_integrity(db_path):
    conn = open_db_copy(db_path)
    try:
        row = conn.execute("PRAGMA integrity_check").fetchone()
        return row[0] if row else "no-result"
    finally:
        conn.close()


def dump_journal(db_path, workdir=None):
    """Digest the journal/audit tables that must survive a restore."""
    conn = open_db_copy(db_path, workdir=workdir)
    try:

        def table_digest(sql, columns):
            rows = conn.execute(sql).fetchall()
            digest = hashlib.sha256()
            for row in rows:
                digest.update(("|".join(str(v) for v in row) + "\n").encode())
            return {
                "columns": columns,
                "count": len(rows),
                "sha256": digest.hexdigest(),
                "maxSeq": rows[-1][0] if rows and isinstance(rows[-1][0], int) else None,
            }

        integrity = conn.execute("PRAGMA integrity_check").fetchone()[0]
        return {
            "integrity_check": integrity,
            "operations": table_digest(
                "SELECT seq, idempotency_key, payload_hash, state, profile,"
                " writer_id, generation FROM operations ORDER BY seq",
                "seq,idempotency_key,payload_hash,state,profile,writer_id,generation",
            ),
            "audit_outbox": table_digest(
                "SELECT seq, event_id, action, outcome, actor_identity"
                " FROM audit_outbox ORDER BY seq",
                "seq,event_id,action,outcome,actor_identity",
            ),
            "operational_receipts": table_digest(
                "SELECT idempotency_key, kind, payload_hash"
                " FROM operational_receipts ORDER BY idempotency_key",
                "idempotency_key,kind,payload_hash",
            ),
            "writer_leases": [
                {
                    "source_key": r[0],
                    "ref_name": r[1],
                    "writer_id": r[2],
                    "generation": r[3],
                    "lease_expires_at_unix": r[4],
                }
                for r in conn.execute(
                    "SELECT source_key, ref_name, writer_id, generation,"
                    " lease_expires_at_unix FROM writer_leases ORDER BY 1, 2"
                ).fetchall()
            ],
        }
    finally:
        conn.close()


def do_backup(args):
    scratch = Path(args.scratch)
    scratch.mkdir(parents=True, exist_ok=True)
    stage = scratch / "stage-backup"
    if stage.exists():
        shutil.rmtree(stage)
    stage_project(args.src, stage)
    manifest = build_manifest(stage)
    tar_path = scratch / "backup.tar.gz"
    with tarfile.open(tar_path, "w:gz") as tar:
        tar.add(stage, arcname=".")
    tar_sha = sha256_file(tar_path)
    summary = {
        "tarSha256": tar_sha,
        "tarBytes": tar_path.stat().st_size,
        "manifestFiles": len(manifest["files"]),
    }
    (scratch / "backup-summary.json").write_text(
        json.dumps(summary, indent=2) + "\n", encoding="utf-8"
    )
    (scratch / "backup.sha256").write_text(tar_sha + "\n", encoding="utf-8")
    announce(
        f"BACKUP_READY sha256={tar_sha} files={summary['manifestFiles']}"
        f" bytes={summary['tarBytes']}"
    )
    if not wait_for(scratch / ".release", args.release_timeout, "release marker"):
        return 2
    announce("BACKUP_DONE")
    return 0


def safe_extract(tar_path, stage):
    stage = Path(stage)
    stage.mkdir(parents=True, exist_ok=True)
    stage_resolved = stage.resolve()
    with tarfile.open(tar_path, "r:gz") as tar:
        for member in tar.getmembers():
            parts = Path(member.name).parts
            if member.name.startswith("/") or ".." in parts:
                raise ValueError(f"unsafe tar member path: {member.name!r}")
            if member.issym() or member.islnk() or member.isdev():
                raise ValueError(f"link/device tar member refused: {member.name!r}")
            target = (stage / member.name).resolve()
            if stage_resolved not in target.parents and target != stage_resolved:
                raise ValueError(f"tar member escapes staging: {member.name!r}")
        tar.extractall(stage, members=tar.getmembers(), filter="data")


def do_restore(args):
    scratch = Path(args.scratch)
    scratch.mkdir(parents=True, exist_ok=True)
    if not wait_for(scratch / ".incoming-ready", args.release_timeout, "incoming tar"):
        return 2
    incoming = scratch / "incoming.tar.gz"
    actual = sha256_file(incoming)
    expected = (args.expected_sha256 or "").strip().lower()
    if not expected or actual != expected:
        announce(
            f"RESTORE_REJECTED reason=sha256-mismatch expected={expected or 'unset'}"
            f" actual={actual}"
        )
        return 1
    dst = Path(args.dst)
    dst.mkdir(parents=True, exist_ok=True)
    occupants = sorted(
        entry.name for entry in dst.iterdir() if entry.name != "lost+found"
    )
    if occupants:
        announce(
            f"RESTORE_REJECTED reason=destination-occupied"
            f" occupants={','.join(occupants[:8])}"
        )
        return 1
    stage = scratch / "stage-restore"
    if stage.exists():
        shutil.rmtree(stage)
    try:
        safe_extract(incoming, stage)
        manifest = verify_manifest(stage)
    except (ValueError, tarfile.TarError, json.JSONDecodeError) as exc:
        announce(f"RESTORE_REJECTED reason=corrupt-copy detail={exc}")
        return 1
    staged_db = stage / DB_REL
    if staged_db.is_file() and sqlite_integrity(staged_db) != "ok":
        announce(f"RESTORE_REJECTED reason=sqlite-integrity detail={sqlite_integrity(staged_db)}")
        return 1
    for name in ("backlog", ".hodei-boards"):
        src_dir = stage / name
        if src_dir.is_dir():
            shutil.copytree(src_dir, dst / name, dirs_exist_ok=True)
    for suffix in ("-wal", "-shm"):
        sidecar = Path(str(dst / DB_REL) + suffix)
        if sidecar.exists():
            sidecar.unlink()
    locks = dst / "backlog" / ".locks"
    if locks.is_dir():
        for mutex in locks.rglob("*.mutex"):
            if mutex.is_dir():
                shutil.rmtree(mutex, ignore_errors=True)
    announce(f"RESTORE_OK files={len(manifest['files'])} tarSha256={actual}")
    return 0


def do_inspect(args):
    scratch = Path(args.scratch)
    scratch.mkdir(parents=True, exist_ok=True)
    src = Path(args.src)
    files = []
    if src.is_dir():
        for dirpath, dirnames, filenames in os.walk(src):
            dirnames.sort()
            for name in sorted(filenames):
                path = Path(dirpath) / name
                if name in ("execution.db-wal", "execution.db-shm"):
                    continue
                files.append(
                    {
                        "path": path.relative_to(src).as_posix(),
                        "sha256": sha256_file(path),
                        "bytes": path.stat().st_size,
                    }
                )
    info = {"files": files, "journal": None}
    db_path = src / DB_REL
    if db_path.is_file():
        try:
            # The ro-mounted WAL copy may need a writable scratch copy
            # (the pod rootfs is read-only; /tmp is not writable there).
            info["journal"] = dump_journal(db_path, workdir=scratch / "inspect-dbcopy")
        except (sqlite3.Error, OSError) as exc:
            info["journal"] = {"error": str(exc)}
    (scratch / "inspect.json").write_text(
        json.dumps(info, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    announce(f"INSPECT_READY files={len(files)}")
    if not wait_for(scratch / ".release", args.release_timeout, "release marker"):
        return 2
    announce("INSPECT_DONE")
    return 0


def do_seed_sentinel(args):
    dst = Path(args.dst)
    dst.mkdir(parents=True, exist_ok=True)
    target = dst / "SENTINEL.txt"
    target.write_text("hdb299-occupied-sentinel\n", encoding="utf-8")
    announce(f"SEEDED path={target} sha256={sha256_file(target)}")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--mode", required=True, choices=("backup", "restore", "inspect", "seed-sentinel")
    )
    parser.add_argument("--src", default="/data")
    parser.add_argument("--dst", default="/data")
    parser.add_argument("--scratch", default="/scratch")
    parser.add_argument("--expected-sha256", default=os.environ.get("EXPECTED_TAR_SHA256", ""))
    parser.add_argument("--release-timeout", type=int, default=1800)
    args = parser.parse_args(argv)
    try:
        if args.mode == "backup":
            return do_backup(args)
        if args.mode == "restore":
            return do_restore(args)
        if args.mode == "inspect":
            return do_inspect(args)
        return do_seed_sentinel(args)
    except (OSError, sqlite3.Error) as exc:
        announce(f"VOLUME_JOB_ERROR mode={args.mode} detail={exc}")
        return 2


if __name__ == "__main__":
    sys.exit(main())
