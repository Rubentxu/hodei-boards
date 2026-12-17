#!/usr/bin/env python3
"""Run the AC6 Rust/original lock interoperability characterization.

The script runs the env-gated Rust integration test `lock_interop` against the
pinned oracle executable and the oracle snapshot's `proper-lockfile` module and
writes a reproducible JSON receipt plus the raw test log. It never downloads or
installs anything.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_LOCK = REPO_ROOT / "compat" / "oracle.lock"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-5" / "lock-interop.json"
HOLDER = REPO_ROOT / "compat" / "runner" / "proper_lock_holder.cjs"

LIMITATIONS = [
    "La exclusión cruzada se demuestra para el lock de edición por tarea en backlog/.locks/task-<id> en cuatro casos: proper-lockfile bloquea a Rust, Rust bloquea al oráculo, un lock Rust retenido 11s (más que stale=10s) sigue bloqueando al oráculo gracias al heartbeat de mtime y el oráculo reclama un lock Rust envejecido; tras esa recuperación stale el holder obsoleto no borra el lock del nuevo propietario y una edición con expectedRevision obsoleta falla con TaskChanged sin tocar la actualización confirmada. La ventana exacta entre la comprobación previa y el intercambio se cubre con tests unitarios deterministas de mutate/locks (el oráculo no coopera con tokens de fencing).",
    "Rust no reclama locks obsoletos dejados por un proceso caído: cualquier directorio existente es contención fail-closed. El oráculo proper-lockfile sí aplica recuperación stale; si un proceso Rust muere, su lock puede requerir limpieza manual o del propio oráculo. Queda limitación explícita de paridad (no afecta a la garantía de no pérdida de AC4 porque la escritura por intercambio y la validación de preimagen restauran cualquier actualización confirmada).",
    "El lock de creación (backlog/.locks/create o <git-common-dir>/backlog.md/locks/create) comparte la convención de directorio en ambas implementaciones, pero la contención cruzada con timeout de 30s no se ejecuta como caso cruzado por coste; los escenarios compat cubren la contención de cada implementación por separado.",
]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def load_toml(path: Path) -> dict[str, Any]:
    import tomllib

    return tomllib.loads(path.read_text(encoding="utf-8"))


def workspace_root() -> Path:
    for candidate in [REPO_ROOT, *REPO_ROOT.parents]:
        if (candidate / "lab" / "backlog-md-oracle").exists():
            return candidate
    return REPO_ROOT.parent


def resolve_oracle(lock: dict[str, Any], override: str | None) -> Path:
    if override:
        return Path(override)
    return workspace_root() / lock["executable"]["path"]


def resolve_node(override: str | None) -> Path | None:
    if override:
        return Path(override)
    env_node = os.environ.get("HODEI_NODE_BIN")
    if env_node:
        return Path(env_node)
    which = shutil.which("node")
    if which:
        return Path(which)
    fallback = Path.home() / ".asdf" / "installs" / "nodejs" / "25.9.0" / "bin" / "node"
    return fallback if fallback.is_file() else None


def resolve_proper_lockfile(override: str | None) -> Path:
    if override:
        return Path(override)
    return workspace_root() / "lab" / "backlog-md-oracle" / "node_modules" / "proper-lockfile"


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


def parse_field(output: str, prefix: str) -> str | None:
    for line in output.splitlines():
        stripped = line.strip()
        index = stripped.find(prefix)
        if index >= 0:
            return stripped[index + len(prefix) :].strip()
    return None


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lock", default=str(DEFAULT_LOCK))
    parser.add_argument("--oracle-bin", default=None)
    parser.add_argument("--node-bin", default=None)
    parser.add_argument("--proper-lockfile", default=None)
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    args = parser.parse_args()

    output = Path(args.output)
    log_path = output.with_suffix(".log")
    lock = load_toml(Path(args.lock))
    oracle = resolve_oracle(lock, args.oracle_bin)
    node = resolve_node(args.node_bin)
    proper_lockfile = resolve_proper_lockfile(args.proper_lockfile)

    receipt: dict[str, Any] = {
        "schema": "hodei-boards/lock-interop@1",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": git_state(),
        "oracle": {
            "commit": lock["snapshot"]["commit"],
            "source_digest": lock["snapshot"]["source_digest"],
            "path": str(oracle),
            "sha256": sha256_file(oracle) if oracle.is_file() else None,
        },
        "node": str(node) if node else None,
        "proper_lockfile": str(proper_lockfile),
        "holder": str(HOLDER),
        "cases": [],
        "limitations": LIMITATIONS,
        "outcome": "BLOCKED",
        "reason": None,
    }

    missing = []
    if not oracle.is_file():
        missing.append(f"oracle executable not found: {oracle}")
    if node is None or not node.is_file():
        missing.append(f"node executable not found: {node}")
    if not (proper_lockfile / "package.json").is_file():
        missing.append(f"proper-lockfile module not found: {proper_lockfile}")
    if not HOLDER.is_file():
        missing.append(f"holder script not found: {HOLDER}")
    if missing:
        receipt["reason"] = "; ".join(missing)
        write_json(output, receipt)
        print(json.dumps(receipt, indent=2, ensure_ascii=False))
        return 1

    env = dict(os.environ)
    env.update(
        {
            "HODEI_ORACLE_BIN": str(oracle),
            "HODEI_NODE_BIN": str(node),
            "HODEI_PROPER_LOCKFILE": str(proper_lockfile),
            "HODEI_LOCK_HOLDER": str(HOLDER),
        }
    )
    command = [
        "cargo",
        "test",
        "--offline",
        "-p",
        "hodei-boards",
        "--test",
        "lock_interop",
        "--",
        "--nocapture",
        "--test-threads=1",
    ]
    receipt["command"] = command
    result = subprocess.run(
        command,
        cwd=REPO_ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=300,
    )
    raw_output = result.stdout + ("\n--- stderr ---\n" + result.stderr if result.stderr else "")
    log_path.parent.mkdir(parents=True, exist_ok=True)
    log_path.write_text(raw_output, encoding="utf-8")
    receipt["log"] = str(log_path.relative_to(REPO_ROOT)) if log_path.is_relative_to(REPO_ROOT) else str(log_path)
    receipt["exit_code"] = result.returncode

    candidate = parse_field(raw_output, "lock_interop candidate=")
    if candidate:
        candidate_path = Path(candidate.split(" oracle=")[0].strip())
        version = None
        if candidate_path.is_file():
            version_run = subprocess.run(
                [str(candidate_path), "--version"],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
            )
            version = version_run.stdout.strip()
        receipt["candidate"] = {
            "path": str(candidate_path),
            "sha256": sha256_file(candidate_path) if candidate_path.is_file() else None,
            "version": version,
        }
    direction_a = parse_field(raw_output, "direction_a=")
    direction_b = parse_field(raw_output, "direction_b=")
    direction_c = parse_field(raw_output, "direction_c=")
    direction_d = parse_field(raw_output, "direction_d=")
    receipt["cases"] = [
        {
            "id": "oracle-proper-lockfile-blocks-rust-edit",
            "direction": "oracle -> rust",
            "outcome": "PASS" if direction_a and direction_a.startswith("PASS") else "FAIL",
            "detail": direction_a,
        },
        {
            "id": "rust-lock-blocks-oracle-edit",
            "direction": "rust -> oracle",
            "outcome": "PASS" if direction_b and direction_b.startswith("PASS") else "FAIL",
            "detail": direction_b,
        },
        {
            "id": "rust-heartbeat-keeps-lock-fresh-beyond-stale",
            "direction": "rust held 11s -> oracle",
            "outcome": "PASS" if direction_c and direction_c.startswith("PASS") else "FAIL",
            "detail": direction_c,
        },
        {
            "id": "oracle-reclaims-stale-rust-lock-and-stale-holder-cannot-delete-new-owner-lock",
            "direction": "aged rust lock -> oracle reclaim -> new owner",
            "outcome": "PASS" if direction_d and direction_d.startswith("PASS") else "FAIL",
            "detail": direction_d,
        },
    ]
    if "lock_interop=SKIP" in raw_output:
        receipt["outcome"] = "BLOCKED"
        receipt["reason"] = "Rust lock_interop test skipped; lab environment variables were not accepted"
    elif (
        result.returncode == 0
        and all(case["outcome"] == "PASS" for case in receipt["cases"])
        and len(receipt["cases"]) == 4
    ):
        receipt["outcome"] = "PASS"
    else:
        receipt["outcome"] = "FAIL"
        receipt["reason"] = f"lock_interop test exited {result.returncode}"

    write_json(output, receipt)
    print(json.dumps(receipt, indent=2, ensure_ascii=False))
    return 0 if receipt["outcome"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
