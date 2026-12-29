#!/usr/bin/env python3
"""Paired performance trial for HDB-267 (proposal/conflict tiers).

Runs the ignored Rust trial `tier_paired_perf_trial` twice as two
independent series (separate processes, HDB267_SERIES=1 and =2) in
--release, parses every HDB267_SAMPLE line, recomputes each arm's
median and Tukey quartiles independently, cross-checks them against
the trial's own HDB267_SUMMARY lines, and writes the complete data
to scripts/hdb267-evidence.json.

Predeclared verdict rules (fixed before running; correction
round, reviewer finding Q2). Design (b): the homogeneous
comparison is pure vs degraded_2x -- the SAME merge+diff
operation, SAME divergent Alpha trio, SAME 20-op batch; the
degraded side only adds a 5000-iteration spin per op, injected
in the trial arm alone, calibrated from the previous round to
an order-2x slowdown. Per-arm corpora/batches are never
conflated: simulate_plan (2-task project + 3-item plan, ops=1)
and the single first apply are descriptive measures only and
take no part in any regression rule.

- Degradation signal (per series): median(degraded_2x) >=
  1.5x median(pure_merge_diff). The effective threshold is
  1.5x on the homogeneous pair, so a ~2x degradation fires it.
- Sustained: the signal appears in BOTH independent series
  (separate processes). Signal in exactly one series is
  declared variation between series. Signal in none means the
  rule did not fire on the injected degradation: the trial is
  insensitive and the run must not be reported as a pass.
- Slow control: in every series the slow-control arm (10x the
  degraded spin dose, same corpus/batch as pure) must exceed
  3x the pure median, as an additional sensitivity check.
- Cross-check: if any arm's Rust summary disagrees with the
  recomputation here (matchesRecomputed=false), this script
  aborts without writing evidence.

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
    mismatched = [
        arm for arm, summary in arms.items()
        if not summary["rustSummaryCrossCheck"]["matchesRecomputed"]
    ]
    if mismatched:
        raise SystemExit(
            f"series {series} aborted: Rust summary cross-check "
            f"failed for arms {mismatched}; no evidence written"
        )
    pure_median = arms["pure_merge_diff"]["medianUs"]
    degraded_median = arms["degraded_2x"]["medianUs"]
    pure_per_op = arms["pure_merge_diff"]["medianUsPerOp"]
    simulate_per_op = arms["simulate_plan"]["medianUsPerOp"]
    # Predeclared homogeneous signal: degraded >= 1.5x pure on
    # the same operation/corpus/batch (integer form).
    degradation_signal = degraded_median * 2 >= pure_median * 3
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
        "degradedRatioVsPure": degraded_median / pure_median,
        "degradationSignal": degradation_signal,
        "descriptivePurePerOpGtSimulatePerOp": pure_per_op > simulate_per_op,
        "descriptivePure200MedianUs": pure_per_op * 200,
        "descriptivePure200GtApplyFirst": pure_per_op * 200 > apply_us,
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
    sustained = all(s["degradationSignal"] for s in series_results)
    any_signal = any(s["degradationSignal"] for s in series_results)
    if sustained:
        classification = "sustained_detection_of_injected_degradation_both_series"
    elif any_signal:
        classification = "variation_between_series"
    else:
        classification = "rule_insensitive_trial_invalid"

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
            "paired": "15 pairs per series; each pair measures pure, degraded_2x, slow-control and simulate arms in rotating order",
            "warmupDiscardedPerSeries": "5 pure batches, 1 slow batch, 1 degraded batch, 2 simulates",
            "corpusByArm": {
                "pure_merge_diff": "divergent Alpha trio, merge+diff per op, batch=20 ops -- side A (clean) of the homogeneous comparison",
                "degraded_2x": "SAME divergent Alpha trio, SAME merge+diff, SAME batch=20 ops as pure, plus 5000 spin iterations per op injected in the trial arm only -- side B (candidate) of the homogeneous comparison",
                "slow_control": "same trio/batch as pure plus 50000 spin iterations per op, trial arm only; sensitivity control",
                "simulate_plan": "2-task project + same 3-item plan per sample, ops=1; descriptive per-phase measure only, excluded from the regression rule",
                "apply_first": "one first apply per series (single sample, descriptive only)",
            },
            "homogeneousComparison": "pure_merge_diff vs degraded_2x: same operation, same corpus, same batch size on both sides; degraded_2x is the same arm with an injected ~2x degradation that lives only in the trial",
            "slowControl": "same pure corpus/batch plus 50000 spin iterations per op (10x the degraded dose), trial arm only, never production code",
            "statistics": "median and Tukey quartiles/IQR and range per arm per series; Rust summary cross-checked against recomputation here; script aborts without writing evidence if any cross-check is false",
            "predeclaredRule": "signal(series) := median(degraded_2x) >= 1.5x median(pure_merge_diff) on the same operation/corpus/batch; sustained := signal in BOTH independent series; exactly one series := variation_between_series; none := rule_insensitive_trial_invalid",
            "sensitivity": "threshold 1.5x on the homogeneous pair, so an injected order-2x degradation fires the signal; the previous round's pure-vs-simulate rule (~63x effective) is retired and simulate is descriptive only",
            "supersedes": "replaces entirely the previous hdb267-evidence.json (benchRevision 40b12bef0aaef5f837d852c8e213a01e966e8dcd, pure-vs-simulate rule); revisions are not mixed",
            "previousFailure": "single samples under load: 200 pure ops 19.02 ms vs one apply 11.84 ms (task text); focused reruns passed",
        },
        "series": series_results,
        "verdict": {
            "slowControlDetectedInEverySeries": all(
                s["slowControlDetected"] for s in series_results
            ),
            "degradationSignalBySeries": [
                s["degradationSignal"] for s in series_results
            ],
            "degradedRatioVsPureBySeries": [
                s["degradedRatioVsPure"] for s in series_results
            ],
            "descriptivePurePerOpGtSimulatePerOpBySeries": [
                s["descriptivePurePerOpGtSimulatePerOp"] for s in series_results
            ],
            "descriptivePure200GtApplyFirstBySeries": [
                s["descriptivePure200GtApplyFirst"] for s in series_results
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
              f"descriptive_pure200_median_us={s['descriptivePure200MedianUs']} "
              f"degraded_ratio_vs_pure={s['degradedRatioVsPure']} "
              f"degradation_signal={s['degradationSignal']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
