#!/usr/bin/env python3
"""Reproducible CLI performance runner for HDB-21 (PERF-01).

Measures complete candidate processes (spawn to exit, full output drained)
over a generated corpus, with warmups discarded, optional CPU affinity via
sched_setaffinity inherited by children, and peak RSS from `/usr/bin/time -v`
on separate reps. Percentiles use the nearest-rank method.

Example (10k gate protocol, 4-CPU affinity):

    python3 run_perf.py --candidate <bin> --corpus <corpus-10000-dir> \
        --label base --out base-10k.json --reps 30 --warmups 5 --cpus 0,1,2,3

The first timed run of each command (before warmups) is reported separately
as `cold_first_ms`: the OS page cache is not purged (no privilege), so it is
a first-run-after-generation figure, declared as such in the report.
"""

import argparse
import hashlib
import json
import os
import platform
import re
import statistics
import subprocess
import sys
import time

COMMANDS = {
    "startup": ["--version"],
    "view_plain": ["task", "view", "TASK-5000", "--plain"],
    "view_json": ["task", "view", "TASK-5000", "--json"],
    "view_missing": ["task", "view", "TASK-999999", "--plain"],
    "list_json": ["task", "list", "--json"],
    "list_plain": ["task", "list", "--plain"],
    "list_count": ["task", "list", "--count", "--plain"],
    "search_plain": ["search", "portal", "--plain"],
    "search_json": ["search", "portal", "--json"],
    "search_count": ["search", "portal", "--count"],
}


def percentile(sorted_values: list[float], pct: float) -> float:
    """Nearest-rank percentile over already-sorted values."""
    if not sorted_values:
        return float("nan")
    import math
    idx = max(0, math.ceil(pct / 100.0 * len(sorted_values)) - 1)
    return sorted_values[idx]


def sha256_of(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run_once(binary: str, corpus: str, argv: list[str], env_extra: dict) -> dict:
    env = dict(os.environ)
    env.pop("BACKLOG_CWD", None)
    env["NO_COLOR"] = "1"
    env["TZ"] = "UTC"
    env.update(env_extra)
    start = time.perf_counter_ns()
    proc = subprocess.run(
        [binary, *argv], cwd=corpus, env=env,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=600,
    )
    elapsed_ms = (time.perf_counter_ns() - start) / 1e6
    return {
        "ms": round(elapsed_ms, 3),
        "exit": proc.returncode,
        "stdout_bytes": len(proc.stdout),
        "stderr": proc.stderr.decode("utf-8", "replace")[-2000:],
    }


def rss_peak_kb(binary: str, corpus: str, argv: list[str], env_extra: dict) -> int | None:
    env = dict(os.environ)
    env.pop("BACKLOG_CWD", None)
    env["NO_COLOR"] = "1"
    env["TZ"] = "UTC"
    env.update(env_extra)
    proc = subprocess.run(
        ["/usr/bin/time", "-v", binary, *argv], cwd=corpus, env=env,
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=600,
    )
    match = re.search(r"Maximum resident set size \(kbytes\): (\d+)", proc.stderr.decode())
    return int(match.group(1)) if match else None


def summarize(samples_ms: list[float]) -> dict:
    ordered = sorted(samples_ms)
    return {
        "n": len(ordered),
        "min_ms": ordered[0],
        "p50_ms": percentile(ordered, 50),
        "p95_ms": percentile(ordered, 95),
        "max_ms": ordered[-1],
        "mean_ms": round(statistics.fmean(ordered), 3),
        "stdev_ms": round(statistics.pstdev(ordered), 3) if len(ordered) > 1 else 0.0,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--corpus", required=True)
    parser.add_argument("--label", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--reps", type=int, default=30)
    parser.add_argument("--warmups", type=int, default=5)
    parser.add_argument("--rss-reps", type=int, default=3)
    parser.add_argument("--cpus", default="0,1,2,3")
    parser.add_argument("--commands", default=",".join(COMMANDS))
    parser.add_argument("--timing-env", action="store_true",
                        help="Pass HDB21_TIMING=1 to children (phase splits).")
    args = parser.parse_args()

    cpus = [int(part) for part in args.cpus.split(",") if part.strip()]
    if cpus:
        os.sched_setaffinity(0, set(cpus))
    env_extra = {"HDB21_TIMING": "1"} if args.timing_env else {}
    load_before = os.getloadavg()

    version = subprocess.run([args.candidate, "--version"], capture_output=True, text=True)
    report = {
        "label": args.label,
        "candidate": os.path.abspath(args.candidate),
        "candidate_sha256": sha256_of(args.candidate),
        "candidate_version": version.stdout.strip(),
        "corpus": os.path.abspath(args.corpus),
        "cpus_affinity": cpus,
        "reps": args.reps,
        "warmups_discarded": args.warmups,
        "rss_reps": args.rss_reps,
        "timing_env": args.timing_env,
        "percentile_method": "nearest-rank",
        "loadavg_before": load_before,
        "host": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "cpu_count": os.cpu_count(),
        },
        "commands": {},
    }
    for name in [part.strip() for part in args.commands.split(",") if part.strip()]:
        argv = COMMANDS[name]
        cold = run_once(args.candidate, args.corpus, argv, env_extra)
        for _ in range(args.warmups):
            run_once(args.candidate, args.corpus, argv, env_extra)
        samples = []
        exits = set()
        stdout_bytes = None
        timing_stderr = None
        for _ in range(args.reps):
            result = run_once(args.candidate, args.corpus, argv, env_extra)
            samples.append(result["ms"])
            exits.add(result["exit"])
            stdout_bytes = result["stdout_bytes"]
            if result["stderr"]:
                timing_stderr = result["stderr"]
        rss_values = [
            value for value in (
                rss_peak_kb(args.candidate, args.corpus, argv, env_extra)
                for _ in range(args.rss_reps)
            ) if value is not None
        ]
        entry = summarize(samples)
        entry.update({
            "cold_first_ms": cold["ms"],
            "cold_first_exit": cold["exit"],
            "exits": sorted(exits),
            "stdout_bytes": stdout_bytes,
            "rss_peak_kb": max(rss_values) if rss_values else None,
            "argv": [os.path.basename(args.candidate), *argv],
        })
        if timing_stderr:
            entry["last_stderr_tail"] = timing_stderr
        report["commands"][name] = entry
        print(f"{name}: p50={entry['p50_ms']}ms p95={entry['p95_ms']}ms "
              f"max={entry['max_ms']}ms rss_kb={entry['rss_peak_kb']} "
              f"cold={entry['cold_first_ms']}ms exit={entry['exits']}", flush=True)
    report["loadavg_after"] = os.getloadavg()
    with open(args.out, "w", encoding="utf-8") as handle:
        json.dump(report, handle, indent=2, sort_keys=True)
        handle.write("\n")
    print(f"wrote {args.out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
