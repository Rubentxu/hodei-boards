#!/usr/bin/env python3
"""Equivalence bench for impact-selected vs full gate runs (HDB-126).

Runs one variant N times (default 5, the acceptance minimum) on the
same tree state and records, per run: wall time (perf_counter),
child CPU time (user+sys delta of RUSAGE_CHILDREN, so cargo/rustc/test
processes are counted), exit code, and whether the run reused the
existing compilation (cargo emitted no ``Compiling hodei-boards``
line). The aggregate reports the median wall and CPU time and the
compilation reuse rate per variant.

Variants:
- ``selected``: the pilot command for a CLI edit change
  (task_edit_command + task_content_edit + cli test binaries).
- ``full``: the pipeline ``workspace-tests`` stage command
  (``cargo test --offline --workspace``).
- ``cold``: the selected command after ``cargo clean -p hodei-boards``
  before every run, i.e. the no-reuse baseline that shows what a
  rejected cache key costs.

Results are appended as JSON lines to ``--out`` so runs can be split
across invocations; ``--aggregate`` prints the per-variant summary
from such a file. Nothing is downloaded (``--offline`` throughout).

Measurement hygiene (HDB-126): this machine's global Cargo config
points every checkout at one shared target directory behind sccache,
and parallel worktrees build there too, so cargo re-emits
``Compiling`` lines even when artifacts are effectively reused. To
measure compilation reuse honestly the bench builds in an isolated
``CARGO_TARGET_DIR`` (a fresh temp directory unless ``--target-dir``
is given) with the rustc wrapper disabled. The first run of the
first variant pays the cold dependency build; later runs measure
the warm steady state the pipeline sees between changes. Keep
``--out`` outside the checkout too: the build script watches the
tree root for dirty detection, so bench writes between runs would
force recompiles by design, not by reuse failure.
"""

from __future__ import annotations

import argparse
import json
import os
import resource
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]

SELECTED_COMMAND = (
    "cargo test --offline -p hodei-boards "
    "--test task_edit_command --test task_content_edit --test cli"
)
FULL_COMMAND = "cargo test --offline --workspace"
COLD_CLEAN_COMMAND = "cargo clean -p hodei-boards"

VARIANTS = {
    "selected": (SELECTED_COMMAND, False),
    "full": (FULL_COMMAND, False),
    "cold": (SELECTED_COMMAND, True),
}


def child_cpu_seconds() -> float:
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def bench_env(target_dir: Path) -> dict[str, str]:
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(target_dir)
    env["CARGO_BUILD_RUSTC_WRAPPER"] = ""
    return env


def run_once(
    variant: str, command: str, cold: bool, run_index: int, target_dir: Path
) -> dict:
    env = bench_env(target_dir)
    if cold:
        cleaned = subprocess.run(
            COLD_CLEAN_COMMAND,
            shell=True,
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
            env=env,
        )
        if cleaned.returncode != 0:
            raise RuntimeError(
                f"cargo clean failed ({cleaned.returncode}): "
                f"{cleaned.stderr.strip()[:200]}"
            )
    cpu_before = child_cpu_seconds()
    started = time.perf_counter()
    completed = subprocess.run(
        command,
        shell=True,
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        check=False,
        env=env,
    )
    wall = time.perf_counter() - started
    cpu = child_cpu_seconds() - cpu_before
    compiling = sum(
        1
        for line in (completed.stderr + completed.stdout).splitlines()
        if line.strip().startswith("Compiling hodei-boards ")
        or line.strip() == "Compiling hodei-boards"
    )
    return {
        "variant": variant,
        "run": run_index,
        "command": command,
        "exitCode": completed.returncode,
        "wallS": round(wall, 3),
        "cpuS": round(cpu, 3),
        "compilingHodeiBoards": compiling,
        "reusedCompilation": compiling == 0,
        "coldCleanBeforeRun": cold,
        "isolatedTargetDir": str(target_dir),
        "rustcWrapper": "",
    }


def aggregate(records: list[dict]) -> dict[str, dict]:
    by_variant: dict[str, list[dict]] = {}
    for record in records:
        by_variant.setdefault(record["variant"], []).append(record)
    summary = {}
    for variant, runs in sorted(by_variant.items()):
        walls = [r["wallS"] for r in runs]
        cpus = [r["cpuS"] for r in runs]
        summary[variant] = {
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
    for variant, data in summary.items():
        print(
            f"variant={variant} runs={data['runs']} "
            f"median_wall_s={data['medianWallS']} "
            f"median_cpu_s={data['medianCpuS']} "
            f"reuse_rate={data['reuseRate']} "
            f"exit_codes={data['exitCodes']}"
        )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--variant", choices=sorted(VARIANTS), default=None)
    parser.add_argument("--target-dir", type=Path, default=None)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--out", type=Path, default=None)
    parser.add_argument("--aggregate", type=Path, default=None)
    args = parser.parse_args()

    if args.aggregate:
        records = [
            json.loads(line)
            for line in args.aggregate.read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]
        print_summary(aggregate(records))
        return 0

    if not args.variant:
        parser.error("--variant is required unless --aggregate is given")
    if args.runs < 5:
        print(
            "WARNING runs<5 does not meet the HDB-126 acceptance minimum",
            file=sys.stderr,
        )
    command, cold = VARIANTS[args.variant]
    target_dir = args.target_dir or Path(
        tempfile.mkdtemp(prefix="hdb126-bench-")
    )
    records = []
    handle = args.out.open("a", encoding="utf-8") if args.out else None
    try:
        for index in range(1, args.runs + 1):
            record = run_once(args.variant, command, cold, index, target_dir)
            records.append(record)
            print(
                f"run variant={record['variant']} n={index} "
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
    print_summary(aggregate(records))
    return 0


if __name__ == "__main__":
    sys.exit(main())
