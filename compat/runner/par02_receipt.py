#!/usr/bin/env python3
"""Reproducible PAR-02 differential receipt for the pinned Backlog.md oracle.

Runs every compat/scenarios/par02-*.json scenario against the pinned oracle
executable and a candidate binary, then writes one consolidated receipt with
the per-scenario outcome, differences, pinned fixture/reference digests and
the Git/version attribution of the candidate build. It never downloads or
installs anything and leaves no temporary evidence in the repository.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

sys.dont_write_bytecode = True

RUNNER_DIR = Path(__file__).resolve().parent
REPO_ROOT = RUNNER_DIR.parents[1]
sys.path.insert(0, str(RUNNER_DIR))

import run_compat  # noqa: E402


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
    except Exception as exc:  # pragma: no cover - attribution only
        return {"error": str(exc)}


def candidate_version(candidate_bin: str) -> str:
    env = dict(os.environ)
    env.update({"NO_COLOR": "1", "TZ": "UTC", "LC_ALL": "C.UTF-8"})
    env.pop("BACKLOG_CWD", None)
    try:
        completed = subprocess.run(
            [candidate_bin, "--version"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            timeout=30,
            env=env,
        )
    except Exception as exc:  # pragma: no cover - attribution only
        return f"unavailable: {exc}"
    if completed.returncode != 0:
        return f"unavailable: exit {completed.returncode}"
    return completed.stdout.strip() or "unavailable: empty output"


def build_receipt(
    lock_path: Path,
    candidate_bin: str,
    oracle_bin: str | None,
) -> dict[str, Any]:
    lock = run_compat.load_toml(lock_path)
    scenarios = sorted((REPO_ROOT / "compat" / "scenarios").glob("par02-*.json"))
    if not scenarios:
        raise SystemExit("no par02 scenarios found")
    results: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory(prefix="hodei-par02-receipt-") as temporary:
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
        "schema": "hodei-boards/par02-receipt@1",
        "program": "PAR-02/HDB-3",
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
            "path": str(Path(candidate_bin).resolve()),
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
        "scenarios": results,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--oracle-bin", default=None)
    parser.add_argument("--lock", default=str(run_compat.DEFAULT_LOCK))
    parser.add_argument(
        "--output", default=str(REPO_ROOT / "compat" / "evidence" / "par02" / "receipt.json")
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
