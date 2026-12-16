#!/usr/bin/env python3
"""Reproducible PAR-02 differential receipt for the pinned Backlog.md oracle.

Runs every compat/scenarios/par02-*.json scenario against the pinned oracle
executable and a candidate binary, then writes one consolidated receipt with
the per-scenario outcome, differences and pinned fixture/reference digests.
It never downloads or installs anything and leaves no temporary evidence in
the repository.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
import tempfile
from pathlib import Path
from typing import Any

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
            "sha256": sha256_file(Path(candidate_bin)),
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
