#!/usr/bin/env python3
"""HDB-55 receipt: repeated runs of the concurrent-edits flake probe.

Protocol (declared, reproducible; see compat/evidence/hdb-55/README.md):

- Target: the single integration test
  ``concurrent_edits_never_lose_successful_updates`` from the
  ``task_mutations`` test binary, executed directly (no cargo overhead
  hiding scheduling jitter).
- Phase A: ``--sequential`` runs back to back.
- Phase B: ``--batches`` batches of ``--batch-size`` instances launched
  in parallel, so several test processes (each spawning 16 concurrent
  ``hodei-boards task edit`` children) contend at once.
- Every run's combined output is kept; failures are also copied to
  per-run logs. The summary JSON records exact counts per phase.
- TMPDIR is inherited from the caller and must live outside every Git
  repository (see HDB-43 audit): the test projects are created under it.

Usage:
  python3 compat/runner/hdb55_receipt.py --bin <task_mutations-binary>
      [--label pre-fix] [--sequential N] [--batches N] [--batch-size N]

Writes compat/evidence/hdb-55/receipt-<label>.json plus logs under
compat/evidence/hdb-55/logs-<label>/. Exit 1 if any run failed.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-55"
TEST_NAME = "concurrent_edits_never_lose_successful_updates"


def run_one(binary: str, tag: str) -> dict:
    started = time.monotonic()
    proc = subprocess.run(
        [binary, "--exact", TEST_NAME, "--nocapture"],
        capture_output=True,
        text=True,
        timeout=300,
    )
    return {
        "tag": tag,
        "exit_code": proc.returncode,
        "passed": proc.returncode == 0,
        "elapsed_s": round(time.monotonic() - started, 3),
        "output": proc.stdout + proc.stderr,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, help="task_mutations test binary")
    parser.add_argument("--label", default="pre-fix")
    parser.add_argument("--sequential", type=int, default=20)
    parser.add_argument("--batches", type=int, default=10)
    parser.add_argument("--batch-size", type=int, default=8)
    args = parser.parse_args()

    binary = str(Path(args.bin).resolve())
    if not Path(binary).is_file():
        parser.error(f"test binary not found: {binary}")

    log_dir = EVIDENCE / f"logs-{args.label}"
    log_dir.mkdir(parents=True, exist_ok=True)
    results: dict[str, list[dict]] = {"sequential": [], "parallel": []}

    for index in range(args.sequential):
        record = run_one(binary, f"seq-{index:03d}")
        results["sequential"].append(record)
        if not record["passed"]:
            (log_dir / f"{record['tag']}.log").write_text(record["output"])
            print(f"FAIL {record['tag']}", flush=True)

    def batch(batch_index: int) -> list[dict]:
        tags = [f"par-b{batch_index:02d}-{i:02d}" for i in range(args.batch_size)]
        with ThreadPoolExecutor(max_workers=args.batch_size) as pool:
            return list(pool.map(lambda tag: run_one(binary, tag), tags))

    for batch_index in range(args.batches):
        records = batch(batch_index)
        results["parallel"].extend(records)
        for record in records:
            if not record["passed"]:
                (log_dir / f"{record['tag']}.log").write_text(record["output"])
                print(f"FAIL {record['tag']}", flush=True)

    def counts(records: list[dict]) -> dict:
        failed = [r for r in records if not r["passed"]]
        return {
            "runs": len(records),
            "passed": len(records) - len(failed),
            "failed": len(failed),
            "failed_tags": [r["tag"] for r in failed],
            "failure_outputs": [
                {"tag": r["tag"], "output": r["output"]} for r in failed
            ],
        }

    receipt = {
        "task": "HDB-55",
        "label": args.label,
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "test": TEST_NAME,
        "binary": binary,
        "tmpdir": os.environ.get("TMPDIR", ""),
        "sequential": counts(results["sequential"]),
        "parallel": counts(results["parallel"]),
    }
    receipt["total_runs"] = receipt["sequential"]["runs"] + receipt["parallel"]["runs"]
    receipt["total_failed"] = (
        receipt["sequential"]["failed"] + receipt["parallel"]["failed"]
    )
    out = EVIDENCE / f"receipt-{args.label}.json"
    out.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")
    print(
        f"sequential: {receipt['sequential']['passed']}/{receipt['sequential']['runs']} passed; "
        f"parallel: {receipt['parallel']['passed']}/{receipt['parallel']['runs']} passed"
    )
    print(f"wrote {out}")
    return 1 if receipt["total_failed"] else 0


if __name__ == "__main__":
    sys.exit(main())
