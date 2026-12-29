#!/usr/bin/env python3
"""Paired performance trial for HDB-267 (proposal/conflict tiers).

Runs the ignored Rust trial `tier_paired_perf_trial` twice as two
independent series (separate processes, HDB267_SERIES=1 and =2) in
--release, parses every HDB267_SAMPLE line, recomputes each arm's
median and Tukey quartiles independently, cross-checks them against
the trial's own HDB267_SUMMARY lines, and writes the complete data
to scripts/hdb267-evidence.json.

Predeclared verdict rules (fixed before running):

- Slow control: the trial only counts as sensitive when, in every
  series, the slow-control arm median exceeds 3x the pure arm
  median (same corpus, same batch size, extra spin work per op).
- Sustained regression: the pure per-operation median exceeds the
  simulate per-operation median in BOTH independent series. If
  only one series shows it, the difference is variation between
  series, not a sustained regression. The original comparison
  (200 pure ops vs one first apply, single samples) is reported
  per series as a secondary, descriptive indicator only.

Nothing is downloaded (--offline throughout). The trial builds in
the default Cargo target; run it when no other compilation is
measuring on the same machine.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import re
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_OUT = REPO_ROOT / "scripts" / "hdb267-evidence.json"
TRIAL_COMMAND = [
    "cargo", "test", "--release", "--offline",
    "-p", "hodei-boards",
    "--test", "proposal_conflict_tiers",
    "tier_paired_perf_trial",
    "--", "--ignored", "--nocapture",
]
KV_RE = re.compile(r"(\w+)=([^\s]+)")


def parse_kv(line: str) -> dict[str, str]:
    return dict(KV_RE.findall(line))


def median(sorted_values: list[int]) -> int:
    mid = len(sorted_values) // 2
    if len(sorted_values) % 2 == 1:
        return sorted_values[mid]
    return sorted_values[mid - 1] // 2 + sorted_values[mid] // 2


def quartiles_tukey(sorted_values: list[int]) -> tuple[int, int]:
    mid = len(sorted_values) // 2
    lower = sorted_values[:mid]
    upper = sorted_values[mid + 1:] if len(sorted_values) % 2 == 1 else sorted_values[mid:]
    return median(lower), median(upper)


def summarize(values: list[int], ops_per_sample: int) -> dict:
    ordered = sorted(values)
    q1, q3 = quartiles_tukey(ordered)
    med = median(ordered)
    return {
        "n": len(ordered),
        "medianUs": med,
        "q1Us": q1,
        "q3Us": q3,
        "iqrUs": q3 - q1,
        "minUs": ordered[0],
        "maxUs": ordered[-1],
        "rangeUs": ordered[-1] - ordered[0],
        "opsPerSample": ops_per_sample,
        "medianUsPerOp": med / ops_per_sample,
    }


def cpu_model() -> str:
    try:
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return "unknown"


def run_series(series: int) -> dict:
    env = dict(os.environ)
    env["HDB267_SERIES"] = str(series)
    proc = subprocess.run(
        TRIAL_COMMAND, cwd=REPO_ROOT, env=env,
        capture_output=True, text=True, check=False,
    )
    output = proc.stdout + proc.stderr
    meta: dict[str, str] = {}
    samples: list[dict] = []
    rust_summaries: dict[str, dict[str, str]] = {}
    apply_us = None
    for line in output.splitlines():
        if "HDB267_META" in line:
            meta = parse_kv(line)
        elif "HDB267_SAMPLE" in line:
            kv = parse_kv(line)
            samples.append({
                "arm": kv["arm"],
                "pair": int(kv["pair"]),
                "elapsedUs": int(kv["elapsed_us"]),
                "ops": int(kv["ops"]),
            })
        elif "HDB267_SUMMARY" in line:
            kv = parse_kv(line)
            rust_summaries[kv["arm"]] = kv
        elif "HDB267_APPLY" in line:
            apply_us = int(parse_kv(line)["elapsed_us"])
    if proc.returncode != 0 or apply_us is None or not samples:
        raise SystemExit(
            f"series {series} failed (exit {proc.returncode}); "
            f"tail:\n" + "\n".join(output.splitlines()[-30:])
        )
    arms: dict[str, dict] = {}
    for arm in sorted({s["arm"] for s in samples}):
        arm_samples = [s for s in samples if s["arm"] == arm]
        summary = summarize(
            [s["elapsedUs"] for s in arm_samples], arm_samples[0]["ops"]
        )
        rust = rust_summaries[arm]
        summary["rustSummaryCrossCheck"] = {
            "medianUs": int(rust["median_us"]),
            "q1Us": int(rust["q1_us"]),
            "q3Us": int(rust["q3_us"]),
            "minUs": int(rust["min_us"]),
            "maxUs": int(rust["max_us"]),
            "matchesRecomputed": (
                int(rust["median_us"]) == summary["medianUs"]
                and int(rust["q1_us"]) == summary["q1Us"]
                and int(rust["q3_us"]) == summary["q3Us"]
                and int(rust["min_us"]) == summary["minUs"]
                and int(rust["max_us"]) == summary["maxUs"]
            ),
        }
        arms[arm] = summary
    pure_per_op = arms["pure_merge_diff"]["medianUsPerOp"]
    simulate_per_op = arms["simulate_plan"]["medianUsPerOp"]
    return {
        "series": series,
        "exitCode": proc.returncode,
        "meta": meta,
        "samples": samples,
        "arms": arms,
        "applyFirstUs": apply_us,
        "slowControlDetected": (
            arms["slow_control"]["medianUs"] > 3 * arms["pure_merge_diff"]["medianUs"]
        ),
        "slowControlRatioVsPure": (
            arms["slow_control"]["medianUs"] / arms["pure_merge_diff"]["medianUs"]
        ),
        "purePerOpGtSimulatePerOp": pure_per_op > simulate_per_op,
        "pure200MedianUs": pure_per_op * 200,
        "pure200GtApplyFirst": pure_per_op * 200 > apply_us,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument(
        "--base-revision",
        default="5cf71babb21ec19d506c18fd8482e9917f675ce3",
        help="branch base the trial was implemented on",
    )
    args = parser.parse_args()

    revision = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=REPO_ROOT,
        capture_output=True, text=True, check=True,
    ).stdout.strip()
    rustc = subprocess.run(
        ["rustc", "--version"], capture_output=True, text=True, check=True
    ).stdout.strip()

    series_results = [run_series(1), run_series(2)]
    sustained = all(s["purePerOpGtSimulatePerOp"] for s in series_results)
    any_indicator = any(s["purePerOpGtSimulatePerOp"] for s in series_results)
    if sustained:
        classification = "sustained_regression"
    elif any_indicator:
        classification = "variation_between_series"
    else:
        classification = "no_regression_in_either_series"

    evidence = {
        "task": "HDB-267",
        "title": "[Boards][SALUD-04] Separar el resultado funcional de "
                 "conflictos de la relacion entre dos cronometros",
        "baseRevision": args.base_revision,
        "benchRevision": revision,
        "machine": {
            "os": platform.system() + " " + platform.machine(),
            "cpuModel": cpu_model(),
            "logicalCpus": os.cpu_count(),
            "rustc": rustc,
            "profile": "release",
        },
        "commands": [
            "HDB267_SERIES=1 " + " ".join(TRIAL_COMMAND),
            "HDB267_SERIES=2 " + " ".join(TRIAL_COMMAND),
        ],
        "design": {
            "trial": "crates/hodei-boards/tests/proposal_conflict_tiers.rs::tier_paired_perf_trial (#[ignore], explicit)",
            "paired": "15 pairs per series; each pair measures pure, slow-control and simulate arms in rotating order over the same fixed corpus",
            "warmupDiscardedPerSeries": "5 pure batches, 1 slow batch, 2 simulates",
            "corpus": "pure: divergent Alpha trio, merge+diff per op, batch=20 ops; simulate: 2-task project + same 3-item plan per sample, ops=1; apply: one first apply per series (single sample, descriptive)",
            "slowControl": "same pure corpus/batch plus 50000 spin iterations per op, trial arm only, never production code",
            "statistics": "median and Tukey quartiles/IQR and range per arm per series; Rust summary cross-checked against recomputation here",
            "sustainedRegressionRule": "pure per-op median > simulate per-op median in BOTH series; one series only is variation",
            "previousFailure": "single samples under load: 200 pure ops 19.02 ms vs one apply 11.84 ms (task text); focused reruns passed",
        },
        "series": series_results,
        "verdict": {
            "slowControlDetectedInEverySeries": all(
                s["slowControlDetected"] for s in series_results
            ),
            "purePerOpGtSimulatePerOpBySeries": [
                s["purePerOpGtSimulatePerOp"] for s in series_results
            ],
            "pure200GtApplyFirstBySeries": [
                s["pure200GtApplyFirst"] for s in series_results
            ],
            "classification": classification,
        },
    }
    args.out.write_text(json.dumps(evidence, indent=2) + "\n")
    print(f"wrote {args.out}")
    print(f"classification={classification}")
    print(f"slowControlDetectedInEverySeries="
          f"{evidence['verdict']['slowControlDetectedInEverySeries']}")
    for s in series_results:
        for arm, summary in sorted(s["arms"].items()):
            print(f"series={s['series']} arm={arm} n={summary['n']} "
                  f"median_us={summary['medianUs']} q1_us={summary['q1Us']} "
                  f"q3_us={summary['q3Us']} iqr_us={summary['iqrUs']} "
                  f"min_us={summary['minUs']} max_us={summary['maxUs']} "
                  f"median_us_per_op={summary['medianUsPerOp']}")
        print(f"series={s['series']} apply_first_us={s['applyFirstUs']} "
              f"pure200_median_us={s['pure200MedianUs']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
