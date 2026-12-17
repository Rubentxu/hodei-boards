#!/usr/bin/env python3
"""Run every compat scenario against the pinned oracle and the Rust candidate.

Aggregates the runner receipts into an attributed JSON receipt. The
intentional raw-bytes observer divergence of par03-raw-observer-divergence is
declared as an expected FAIL; every other scenario, including the PAR-04
content, markers/fences and mixed batch scenarios, must end in PASS.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-6" / "scenarios.json"
RUNNER = REPO_ROOT / "compat" / "runner" / "run_compat.py"
SCENARIOS_DIR = REPO_ROOT / "compat" / "scenarios"
EXPECTED_FAILURES = {"par03-raw-observer-divergence"}
EXPECTED_FAILURE_NOTE = (
    "par03-raw-observer-divergence falla de forma intencional solo en raw_files: "
    "el comparador de texto ordinario (files) iguala ambos resultados (AC8 de HDB-5)."
)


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


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", default=os.environ.get("HODEI_CANDIDATE_BIN"))
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    parser.add_argument("--scenario", action="append", default=None)
    args = parser.parse_args()
    if not args.candidate_bin:
        print("--candidate-bin or HODEI_CANDIDATE_BIN is required", file=sys.stderr)
        return 2
    candidate = args.candidate_bin
    output = Path(args.output)
    version_run = subprocess.run(
        [candidate, "--version"], cwd=REPO_ROOT, capture_output=True, text=True
    )
    scenarios = (
        [Path(item) for item in args.scenario]
        if args.scenario
        else sorted(SCENARIOS_DIR.glob("*.json"))
    )
    receipt: dict[str, Any] = {
        "schema": "hodei-boards/hdb-6-scenarios@1",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": git_state(),
        "candidate": {
            "path": candidate,
            "sha256": sha256_file(Path(candidate)) if Path(candidate).is_file() else None,
            "version": version_run.stdout.strip(),
        },
        "all_ok": False,
        "expected_failure_note": EXPECTED_FAILURE_NOTE,
        "results": [],
    }
    if not Path(candidate).is_file():
        receipt["reason"] = f"candidate executable not found: {candidate}"
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(json.dumps(receipt, indent=2, ensure_ascii=False))
        return 1

    all_ok = True
    for scenario_path in scenarios:
        scenario = json.loads(scenario_path.read_text(encoding="utf-8"))
        name = scenario["id"]
        expected = "FAIL" if name in EXPECTED_FAILURES else "PASS"
        tmpdir = tempfile.mkdtemp(prefix="hdb6-scenario-")
        command = [
            sys.executable,
            str(RUNNER),
            "--scenario",
            str(scenario_path),
            "--candidate-bin",
            candidate,
            "--output",
            tmpdir,
        ]
        process = subprocess.run(
            command,
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            timeout=300,
            env={**os.environ, "NO_COLOR": "1"},
        )
        receipt_path = Path(tmpdir) / name / "receipt.json"
        comparison_path = Path(tmpdir) / name / "comparison.json"
        scenario_result: dict[str, Any]
        if receipt_path.is_file():
            runner_receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
            comparison = (
                json.loads(comparison_path.read_text(encoding="utf-8"))
                if comparison_path.is_file()
                else {}
            )
            outcome = runner_receipt.get("outcome")
            differences = comparison.get("differences", [])
            scenario_result = {
                "scenario": name,
                "fixture": scenario.get("fixture"),
                "expected": expected,
                "outcome": outcome,
                "ok": outcome == expected,
                "reason": runner_receipt.get("reason"),
                "differences": differences,
                "command": command,
            }
        else:
            all_ok = False
            scenario_result = {
                "scenario": name,
                "fixture": scenario.get("fixture"),
                "expected": expected,
                "outcome": "NOT_RUN",
                "ok": False,
                "reason": f"runner exited {process.returncode}: {process.stderr.strip()[-300:]}",
                "differences": [],
                "command": command,
            }
        if not scenario_result["ok"]:
            all_ok = False
        receipt["results"].append(scenario_result)

    receipt["all_ok"] = all_ok
    if not all_ok:
        receipt["reason"] = "one or more scenarios did not match the expected outcome"
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(
        json.dumps(
            {
                "schema": receipt["schema"],
                "all_ok": all_ok,
                "results": [
                    {"scenario": item["scenario"], "outcome": item["outcome"], "ok": item["ok"]}
                    for item in receipt["results"]
                ],
            },
            indent=2,
            ensure_ascii=False,
        )
    )
    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main())
