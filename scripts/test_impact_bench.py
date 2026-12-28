#!/usr/bin/env python3
"""Unit tests for the HDB-147 worktree reuse bench (scripts/impact_bench.py).

Run with: python3 scripts/test_impact_bench.py
"""

import os
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import impact_bench as bench


def base_key(**overrides):
    key = {
        "toolchain": "rustc 1.99.0 (test)",
        "target": "host",
        "flags": "",
        "features": "",
        "lockfile": "a" * 64,
    }
    key.update(overrides)
    return key


def record(profile="isolated", wall=1.0, exit_code=0, fingerprint="f" * 64,
           reused=True, command="cargo test --offline -p fixture"):
    return {
        "variant": "selected",
        "profile": profile,
        "command": command,
        "wallS": wall,
        "cpuS": wall / 2,
        "lockWaitS": 0.0,
        "diskDeltaBytes": 100,
        "reusedCompilation": reused,
        "exitCode": exit_code,
        "compatibilityFingerprint": fingerprint,
        "cacheAbsent": profile == "absent",
    }


class CompatibilityKeyTest(unittest.TestCase):
    def test_identical_key_is_compatible(self):
        result = bench.assess_compatibility(base_key(), base_key())
        self.assertTrue(result["compatible"])
        self.assertEqual(result["action"], "reuse")

    def test_each_axis_mismatch_rejects_reuse(self):
        for axis, value in (
            ("toolchain", "rustc 1.80.0"),
            ("target", "x86_64-unknown-linux-gnu"),
            ("flags", "-C target-cpu=native"),
            ("features", "hosted-postgres"),
            ("lockfile", "b" * 64),
        ):
            result = bench.assess_compatibility(
                base_key(), base_key(**{axis: value})
            )
            self.assertFalse(result["compatible"], axis)
            self.assertEqual(result["mismatchedAxes"], [axis], axis)
            self.assertEqual(result["action"], "reject-reuse", axis)

    def test_missing_stored_key_rejects_reuse(self):
        result = bench.assess_compatibility(None, base_key())
        self.assertFalse(result["compatible"])
        self.assertEqual(result["mismatchedAxes"], list(bench.COMPAT_AXES))

    def test_features_and_flags_normalized(self):
        left = bench.compatibility_key(
            toolchain="rustc test", target="host", flags="-C  opt-level=2",
            features="b,a", lockfile_digest="x",
        )
        right = bench.compatibility_key(
            toolchain="rustc test", target="host", flags=" -C opt-level=2 ",
            features="a,b", lockfile_digest="x",
        )
        self.assertEqual(left, right)
        self.assertTrue(
            bench.assess_compatibility(left, right)["compatible"]
        )

    def test_missing_lockfile_digest_is_missing(self):
        key = bench.compatibility_key(
            toolchain="t", target="host", lockfile=Path("/nonexistent")
        )
        self.assertEqual(key["lockfile"], "missing")


class ResolveTargetDirTest(unittest.TestCase):
    def test_cache_compatible_namespaces_by_fingerprint(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            first = bench.resolve_target_dir(
                "cache-compatible", base, base_key(), None
            )
            again = bench.resolve_target_dir(
                "cache-compatible", base, base_key(), base_key()
            )
            self.assertEqual(first, again)
            self.assertEqual(first.parent, base)

    def test_cache_compatible_mismatch_never_shares_artifacts(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            stored_dir = bench.resolve_target_dir(
                "cache-compatible", base, base_key(), None
            )
            other = bench.resolve_target_dir(
                "cache-compatible", base,
                base_key(flags="-C target-cpu=native"), base_key(),
            )
            self.assertNotEqual(stored_dir, other)

    def test_shared_falls_back_on_mismatch(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            self.assertEqual(
                bench.resolve_target_dir(
                    "shared", base, base_key(), base_key()
                ),
                base,
            )
            self.assertNotEqual(
                bench.resolve_target_dir(
                    "shared", base, base_key(toolchain="other"), base_key()
                ),
                base,
            )

    def test_stored_key_roundtrip(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            self.assertIsNone(bench.load_stored_key(base))
            bench.save_stored_key(base, base_key())
            self.assertEqual(bench.load_stored_key(base), base_key())


class MetricsTest(unittest.TestCase):
    def test_disk_bytes_sums_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "a.bin").write_bytes(b"x" * 10)
            (root / "sub").mkdir()
            (root / "sub" / "b.bin").write_bytes(b"y" * 5)
            self.assertEqual(bench.disk_bytes(root), 15)
            self.assertEqual(bench.disk_bytes(root / "absent"), 0)

    def test_lock_wait_measures_contention(self):
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp)
            target.mkdir(exist_ok=True)
            lock_path = target / ".cargo-lock"
            lock_path.touch()
            started = time.perf_counter()
            fd = os.open(str(lock_path), os.O_RDWR)

            def release_soon():
                time.sleep(0.25)
                os.close(fd)

            holder = threading.Thread(target=release_soon)
            holder.start()
            import fcntl

            fcntl.flock(fd, fcntl.LOCK_EX)
            waited, contended = bench.measure_lock_wait(target, timeout_s=5)
            holder.join()
            self.assertTrue(contended)
            self.assertGreaterEqual(waited, 0.15)
            self.assertLess(time.perf_counter() - started, 5)

    def test_lock_wait_free_is_near_zero(self):
        with tempfile.TemporaryDirectory() as tmp:
            waited, contended = bench.measure_lock_wait(Path(tmp))
            self.assertFalse(contended)
            self.assertLess(waited, 0.5)


class RunOnceTest(unittest.TestCase):
    def test_run_once_records_all_metrics_without_cargo(self):
        fake = subprocess.CompletedProcess(
            args="cargo test", returncode=0,
            stdout="test ok\n",
            stderr="Blocking waiting for file lock\nCompiling hodei-boards v0.1.0\n",
        )
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "target"
            with mock.patch.object(
                bench.subprocess, "run", return_value=fake
            ) as run:
                result = bench.run_once(
                    "selected", "cargo test --offline -p fixture", False,
                    1, target, profile="absent",
                    compat_key=base_key(),
                )
            self.assertEqual(result["profile"], "absent")
            self.assertTrue(result["cacheAbsent"])
            self.assertEqual(result["cacheHitsStatus"], "NOT_RUN wrapper-disabled")
            self.assertEqual(result["lockBlockingLines"], 1)
            self.assertFalse(result["reusedCompilation"])
            self.assertEqual(result["compilationHits"], 0)
            self.assertIn("lockWaitS", result)
            self.assertIn("diskDeltaBytes", result)
            _, kwargs = run.call_args
            self.assertEqual(kwargs["env"]["CARGO_BUILD_RUSTC_WRAPPER"], "")
            self.assertEqual(kwargs["env"]["CARGO_TARGET_DIR"], str(target))


class SelectProfileTest(unittest.TestCase):
    def summary(self, wall, exit_codes=(0,), fingerprint="f" * 64, runs=2):
        return {
            "runs": runs,
            "medianWallS": wall,
            "exitCodes": list(exit_codes),
            "compatibilityFingerprint": fingerprint,
        }

    def test_selects_faster_only_with_identical_results(self):
        result = bench.select_profile(
            {
                "isolated": self.summary(10.0),
                "cache-compatible": self.summary(4.0),
            }
        )
        self.assertEqual(result["selected"], "cache-compatible")

    def test_no_improvement_means_no_selection(self):
        result = bench.select_profile(
            {
                "isolated": self.summary(4.0),
                "shared": self.summary(9.0),
            }
        )
        self.assertIsNone(result["selected"])
        self.assertEqual(result["reason"], "no-improvement-over-incumbent")

    def test_different_exit_codes_block_selection(self):
        result = bench.select_profile(
            {
                "isolated": self.summary(10.0),
                "shared": self.summary(1.0, exit_codes=(101,)),
            }
        )
        self.assertIsNone(result["selected"])
        self.assertEqual(result["reason"], "exit-codes-differ")

    def test_different_fingerprint_blocks_selection(self):
        result = bench.select_profile(
            {
                "isolated": self.summary(10.0),
                "shared": self.summary(1.0, fingerprint="e" * 64),
            }
        )
        self.assertIsNone(result["selected"])
        self.assertEqual(result["reason"], "environment-mismatch")

    def test_missing_incumbent_blocks_selection(self):
        result = bench.select_profile({"shared": self.summary(1.0)})
        self.assertIsNone(result["selected"])
        self.assertEqual(result["reason"], "incumbent-not-run")


class ComparisonTest(unittest.TestCase):
    def test_rows_carry_commands_and_not_run_is_separated(self):
        records = [
            record(profile="isolated", wall=2.0),
            record(profile="cache-compatible", wall=1.0),
        ]
        comparison = bench.build_comparison(records)
        self.assertTrue(comparison["sameEnvironment"])
        rows = {row["profile"]: row for row in comparison["rows"]}
        self.assertEqual(
            rows["isolated"]["command"],
            "cargo test --offline -p fixture",
        )
        self.assertEqual(
            {e["profile"] for e in comparison["notRun"]},
            {"shared", "absent"},
        )
        self.assertEqual(
            comparison["profileSelection"]["selected"],
            "cache-compatible",
        )

    def test_environment_mismatch_is_reported(self):
        records = [
            record(profile="isolated"),
            record(profile="shared", fingerprint="e" * 64),
        ]
        comparison = bench.build_comparison(records)
        self.assertFalse(comparison["sameEnvironment"])
        self.assertEqual(len(comparison["compatibilityFingerprints"]), 2)
        self.assertIsNone(comparison["profileSelection"]["selected"])

    def test_mixed_fingerprint_within_profile_blocks_selection(self):
        # Reviewer counterexample (HDB-147 AC2): --out accumulates
        # invocations, so a profile can mix fingerprints; when the
        # last shared record carries the majority fingerprint the
        # old aggregate trusted it and selected despite
        # same_environment=False.
        records = [
            record(profile="isolated", wall=10.0),
            record(profile="shared", wall=5.0, fingerprint="e" * 64),
            record(profile="shared", wall=5.0),
            record(profile="cache-compatible", wall=1.0),
        ]
        summaries = bench.aggregate_by_profile(records)
        self.assertIsNone(
            summaries["shared"]["compatibilityFingerprint"]
        )
        comparison = bench.build_comparison(records)
        self.assertFalse(comparison["sameEnvironment"])
        self.assertIsNone(comparison["profileSelection"]["selected"])
        self.assertEqual(
            comparison["profileSelection"]["reason"],
            "environment-mismatch",
        )

    def test_mixed_fingerprint_incumbent_blocks_selection(self):
        records = [
            record(profile="isolated", wall=10.0, fingerprint="e" * 64),
            record(profile="isolated", wall=10.0),
            record(profile="shared", wall=1.0),
        ]
        summaries = bench.aggregate_by_profile(records)
        self.assertIsNone(
            summaries["isolated"]["compatibilityFingerprint"]
        )
        selection = bench.select_profile(summaries)
        self.assertIsNone(selection["selected"])
        self.assertEqual(selection["reason"], "environment-mismatch")

    def test_homogeneous_profiles_still_select(self):
        records = [
            record(profile="isolated", wall=10.0),
            record(profile="shared", wall=5.0),
            record(profile="shared", wall=5.0),
            record(profile="cache-compatible", wall=1.0),
        ]
        summaries = bench.aggregate_by_profile(records)
        self.assertEqual(
            summaries["shared"]["compatibilityFingerprint"], "f" * 64
        )
        comparison = bench.build_comparison(records)
        self.assertTrue(comparison["sameEnvironment"])
        self.assertEqual(
            comparison["profileSelection"]["selected"],
            "cache-compatible",
        )

    def test_aggregate_keeps_hdb126_shape(self):
        records = [record(wall=1.0), record(wall=3.0)]
        summary = bench.aggregate(records)
        self.assertEqual(summary["selected"]["runs"], 2)
        self.assertEqual(
            summary["selected"]["medianWallS"],
            statistics.median([1.0, 3.0]),
        )
        self.assertIn("medianLockWaitS", summary["selected"])


if __name__ == "__main__":
    unittest.main()
