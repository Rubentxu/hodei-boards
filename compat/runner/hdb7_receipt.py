#!/usr/bin/env python3
"""Reproducible HDB-7 (PAR-10) differential receipt for document management.

Runs every compat/scenarios/hdb7-*.json scenario against the pinned oracle
executable and a candidate binary, then writes one consolidated receipt with
the per-scenario outcome, differences and pinned fixture/reference digests.
It never downloads or installs anything and leaves no temporary evidence in
the repository.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

RUNNER_DIR = Path(__file__).resolve().parent
REPO_ROOT = RUNNER_DIR.parents[1]
sys.path.insert(0, str(RUNNER_DIR))

import run_compat  # noqa: E402

LIMITATIONS = [
    "La evidencia cubre las superficies doc create/update/view/list/archive/restore/delete y selectores managed/file; doc search se conecta en PAR-09/HDB-15 y no se implementa en este corte.",
    "Los textos de --help de doc siguen el estilo conciso ya usado por task/config en el producto y no replican literalmente la ayuda de commander del oráculo; los canales comparados en los escenarios no incluyen invocaciones de ayuda.",
    "Los locks de documento de Rust son fail-closed y no reclaman locks obsoletos; el oráculo recupera directorios stale tras 10s. Los escenarios preparan locks frescos con fixture_prepare, igual que la evidencia de HDB-5.",
    "La ejecución cruzada de locks de documento entre oráculo y Rust se acredita aparte en compat/evidence/hdb-7/document-lock-interop.json; el lock de creación con timeout de 30s no se cruza entre implementaciones por coste.",
    "El descubrimiento de documentos no escanea IDs reservados en ramas Git; solo docs y archive/docs, como en los escenarios observados.",
]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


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


def candidate_version(candidate_bin: str) -> str | None:
    try:
        result = subprocess.run(
            [candidate_bin, "--version"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            timeout=10,
        )
        return result.stdout.strip() if result.returncode == 0 else None
    except Exception:  # pragma: no cover - lab attribution only
        return None


def build_receipt(
    lock_path: Path,
    candidate_bin: str,
    oracle_bin: str | None,
) -> dict[str, Any]:
    lock = run_compat.load_toml(lock_path)
    scenarios = sorted((REPO_ROOT / "compat" / "scenarios").glob("hdb7-*.json"))
    if not scenarios:
        raise SystemExit("no hdb7 scenarios found")
    results: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory(prefix="hodei-hdb7-receipt-") as temporary:
        evidence_root = Path(temporary)
        for scenario_path in scenarios:
            scenario = run_compat.load_json(scenario_path)
            receipt = run_compat.evaluate(
                lock_path,
                scenario_path,
                oracle_bin,
                evidence_root,
                False,
                candidate_bin,
            )
            results.append(
                {
                    "id": scenario["id"],
                    "path": scenario_path.relative_to(REPO_ROOT).as_posix(),
                    "outcome": receipt["outcome"],
                    "differences": receipt["differences"],
                    "reason": receipt["reason"],
                    "fixture": scenario["fixture"],
                    "fixture_config": scenario.get("fixture_config", "backlog/config.yml"),
                    "fixture_config_sha256": scenario.get("fixture_config_sha256"),
                    "fixture_tree_sha256": scenario.get("fixture_tree_sha256"),
                    "channels": scenario["channels"],
                    "step_channels": receipt["step_channels"],
                    "normalizations": [
                        entry["name"] for entry in scenario["normalizations"]
                    ],
                    "steps": [step["name"] for step in scenario["steps"]],
                    "oracle_sha256": receipt["oracle"]["sha256"],
                    "candidate_sha256": receipt["candidate"]["sha256"]
                    if receipt.get("candidate")
                    else None,
                }
            )
    passed = [entry for entry in results if entry["outcome"] == run_compat.STATE_PASS]
    return {
        "schema": "hodei-boards/hdb7-receipt@1",
        "program": "PAR-10/HDB-7",
        "generated_at": __import__("datetime").datetime.now(
            __import__("datetime").timezone.utc
        ).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": git_state(),
        "lock": {
            "path": lock_path.relative_to(REPO_ROOT).as_posix(),
            "sha256": sha256_file(lock_path),
            "snapshot": {
                "commit": lock["snapshot"]["commit"],
                "source_digest": lock["snapshot"]["source_digest"],
                "package_version": lock["snapshot"]["package_version"],
            },
            "host": lock["host"],
        },
        "candidate": {
            "path": candidate_bin,
            "sha256": sha256_file(Path(candidate_bin)),
            "version": candidate_version(candidate_bin),
            "runtime": "candidate built executable",
        },
        "summary": {
            "total": len(results),
            "pass": len(passed),
            "all_pass": len(passed) == len(results),
            "non_pass": [
                entry["id"]
                for entry in results
                if entry["outcome"] != run_compat.STATE_PASS
            ],
        },
        "limitations": LIMITATIONS,
        "scenarios": results,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--oracle-bin", default=None)
    parser.add_argument("--lock", default=str(run_compat.DEFAULT_LOCK))
    parser.add_argument(
        "--output", default=str(REPO_ROOT / "compat" / "evidence" / "hdb-7" / "receipt.json")
    )
    args = parser.parse_args()
    lock_path = Path(args.lock).resolve()
    receipt = build_receipt(lock_path, args.candidate_bin, args.oracle_bin)
    output = Path(args.output)
    run_compat.write_json(output, receipt)
    print(json.dumps(receipt["summary"], indent=2, ensure_ascii=False))
    return 0 if receipt["summary"]["all_pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
