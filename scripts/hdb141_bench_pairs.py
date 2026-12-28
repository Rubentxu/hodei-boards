#!/usr/bin/env python3
"""Five cold/hot pilot-vs-total measurement pairs (HDB-141).

Procedure (AC2), interleaved so both variants share the same machine
load window pair by pair:

- for each pair index 1..N (default 5, the acceptance minimum):
  - cold pilot: ``cargo clean -p hodei-boards``, then the pilot
    command (task_edit_command + task_content_edit + cli binaries);
  - cold total: clean again, then ``cargo test --offline --workspace``;
  - hot pilot: pilot command with no clean (compilation reuse);
  - hot total: full workspace command with no clean.
- one isolated CARGO_TARGET_DIR for the whole set and the rustc
  wrapper disabled, exactly as scripts/impact_bench.py documents:
  the machine-global shared target behind sccache destroys the
  reuse signal. The first cold run pays the cold dependency build;
  medians over the five pairs are the reported end-to-end times.
- wall time is perf_counter and CPU is the RUSAGE_CHILDREN delta,
  recorded per run by impact_bench.run_once; this script only adds
  the pair/condition labels and the interleaving.

Results are appended as JSON lines to --out (keep it outside the
checkout; bench writes inside the tree would force recompiles).
--aggregate reprints the per-condition summary from such a file.
Nothing is downloaded (--offline throughout).
"""

from __future__ import annotations

import argparse
import json
import statistics
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import impact_bench as bench

REPO_ROOT = Path(__file__).resolve().parents[1]

# (condition label, cold-clean before run) in execution order.
CONDITIONS = (("cold", True), ("hot", False))
VARIANT_ORDER = ("selected", "full")


def run_pairs(pairs: int, target_dir: Path, out: Path | None) -> list[dict]:
    records: list[dict] = []
    handle = out.open("a", encoding="utf-8") if out else None
    try:
        for pair in range(1, pairs + 1):
            for condition, cold in CONDITIONS:
                for variant in VARIANT_ORDER:
                    command, _ = bench.VARIANTS[variant]
                    record = bench.run_once(
                        variant, command, cold, pair, target_dir
                    )
                    record["pair"] = pair
                    record["condition"] = condition
                    record["hdb141Variant"] = (
                        "pilot" if variant == "selected" else "total"
                    )
                    records.append(record)
                    print(
                        f"pair={pair} condition={condition} "
                        f"variant={record['hdb141Variant']} "
                        f"wall_s={record['wallS']} cpu_s={record['cpuS']} "
                        f"exit={record['exitCode']} "
                        f"reused={record['reusedCompilation']}",
                        flush=True,
                    )
                    if handle:
                        handle.write(json.dumps(record) + "\n")
                        handle.flush()
    finally:
        if handle:
            handle.close()
    return records


def summarize(records: list[dict]) -> dict[str, dict]:
    groups: dict[tuple[str, str], list[dict]] = {}
    for record in records:
        key = (record.get("condition", "cold" if record.get("coldCleanBeforeRun") else "hot"),
               record.get("hdb141Variant", record["variant"]))
        groups.setdefault(key, []).append(record)
    summary: dict[str, dict] = {}
    for (condition, variant), runs in sorted(groups.items()):
        walls = [r["wallS"] for r in runs]
        cpus = [r["cpuS"] for r in runs]
        label = f"{condition}-{variant}"
        summary[label] = {
            "runs": len(runs),
            "medianWallS": round(statistics.median(walls), 3),
            "medianCpuS": round(statistics.median(cpus), 3),
            "reuseRate": round(
                sum(1 for r in runs if r["reusedCompilation"]) / len(runs), 3
            ),
            "exitCodes": sorted({r["exitCode"] for r in runs}),
            "wallsS": walls,
            "cpusS": cpus,
        }
    return summary


def print_summary(summary: dict[str, dict]) -> None:
    for label, data in sorted(summary.items()):
        print(
            f"{label} runs={data['runs']} "
            f"median_wall_s={data['medianWallS']} "
            f"median_cpu_s={data['medianCpuS']} "
            f"reuse_rate={data['reuseRate']} "
            f"exit_codes={data['exitCodes']} walls_s={data['wallsS']}"
        )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pairs", type=int, default=5)
    parser.add_argument("--target-dir", type=Path, default=None)
    parser.add_argument("--out", type=Path, default=None)
    parser.add_argument("--summary-out", type=Path, default=None)
    parser.add_argument("--aggregate", type=Path, default=None)
    args = parser.parse_args()

    if args.aggregate:
        records = [
            json.loads(line)
            for line in args.aggregate.read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]
        print_summary(summarize(records))
        return 0
    if args.pairs < 5:
        print(
            "WARNING pairs<5 does not meet the HDB-141 acceptance minimum",
            file=sys.stderr,
        )
    target_dir = args.target_dir or Path(
        tempfile.mkdtemp(prefix="hdb141-bench-")
    )
    print(f"isolated_target_dir={target_dir}", flush=True)
    records = run_pairs(args.pairs, target_dir, args.out)
    summary = summarize(records)
    print_summary(summary)
    if args.summary_out:
        args.summary_out.write_text(
            json.dumps(summary, indent=2) + "\n", encoding="utf-8"
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
