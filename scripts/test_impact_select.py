#!/usr/bin/env python3
"""Unit tests for the HDB-126 impact selector (scripts/impact_select.py).

Run with: python3 scripts/test_impact_select.py
"""

import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import impact_select as sel


def base_key(**overrides):
    key = {
        "toolchain": "rustc 1.99.0 (test)",
        "profile": "debug",
        "features": "",
        "lockfile": "a" * 64,
    }
    key.update(overrides)
    return key


class PilotSelectionTest(unittest.TestCase):
    def test_task_edit_command_module_is_pilot(self):
        plan = sel.build_plan(["crates/hodei-boards/src/task_edit_command.rs"])
        self.assertEqual(plan["mode"], "targeted")
        self.assertIn("compat", plan["selectedSuites"])
        self.assertIn(sel.PILOT_SUITE, plan["selectedSuites"])
        self.assertNotIn("workspace-tests", plan["selectedSuites"])
        pilot = [d for d in plan["decisions"] if d["suite"] == sel.PILOT_SUITE][0]
        self.assertTrue(pilot["selected"])
        self.assertEqual(pilot["command"], sel.PILOT_COMMAND)
        self.assertIn(
            "pilot-edit:crates/hodei-boards/src/task_edit_command.rs",
            pilot["reasons"],
        )
        full = [d for d in plan["decisions"] if d["suite"] == "workspace-tests"][0]
        self.assertFalse(full["selected"])
        self.assertTrue(any(r.startswith("narrowed-to-pilot:") for r in full["reasons"]))

    def test_pilot_test_files_keep_the_pilot(self):
        for path in (
            "crates/hodei-boards/tests/task_edit_command.rs",
            "crates/hodei-boards/tests/task_content_edit.rs",
            "crates/hodei-boards/tests/cli.rs",
        ):
            plan = sel.build_plan([path])
            self.assertEqual(plan["mode"], "targeted", path)
            self.assertIn(sel.PILOT_SUITE, plan["selectedSuites"], path)
            pilot = [d for d in plan["decisions"] if d["suite"] == sel.PILOT_SUITE][0]
            self.assertEqual(pilot["command"], sel.PILOT_COMMAND, path)

    def test_single_test_file_selects_only_its_binary(self):
        plan = sel.build_plan(["crates/hodei-boards/tests/claims.rs"])
        self.assertEqual(plan["mode"], "targeted")
        self.assertEqual(len(plan["selectedSuites"]), 1)
        self.assertIn("claims", plan["selectedSuites"][0])
        decision = plan["decisions"][-1]
        self.assertIn("cargo test --offline -p hodei-boards --test claims",
                      decision["command"])


class BroadSelectionTest(unittest.TestCase):
    def assert_broad(self, path, trigger_prefix):
        plan = sel.build_plan([path])
        self.assertEqual(plan["mode"], "broad", path)
        self.assertEqual(plan["selectedSuites"], sel.PIPELINE_SUITES)
        self.assertTrue(
            any(t.startswith(trigger_prefix) for t in plan["broadTriggers"]),
            plan["broadTriggers"],
        )

    def test_unknown_change_widens(self):
        self.assert_broad("mystery/file.bin", "unknown:")

    def test_shared_contract_core_widens(self):
        self.assert_broad(
            "crates/hodei-boards-core/src/lib.rs", "shared-contract:"
        )

    def test_shared_contract_capabilities_widens(self):
        self.assert_broad(
            "crates/hodei-boards/src/capabilities.rs", "shared-contract:"
        )

    def test_config_lockfile_widens(self):
        self.assert_broad("Cargo.lock", "config:")

    def test_config_pipeline_widens(self):
        self.assert_broad("pipeline.kts", "config:")

    def test_config_crate_manifest_widens(self):
        self.assert_broad("crates/hodei-boards/Cargo.toml", "config:")

    def test_cli_aggregator_change_widens(self):
        # cli.rs aggregates sync, hooks, worktree, daemon, ...; while it
        # stays an aggregator it is not pilot scope and widens to broad.
        self.assert_broad("crates/hodei-boards/src/cli.rs", "unknown:")

    def test_mixed_cli_and_edit_change_widens(self):
        plan = sel.build_plan([
            "crates/hodei-boards/src/cli.rs",
            "crates/hodei-boards/src/task_edit_command.rs",
        ])
        self.assertEqual(plan["mode"], "broad")
        self.assertEqual(plan["selectedSuites"], sel.PIPELINE_SUITES)
        self.assertIn(
            "unknown:crates/hodei-boards/src/cli.rs", plan["broadTriggers"]
        )
        self.assertEqual(
            plan["categories"]["crates/hodei-boards/src/task_edit_command.rs"],
            "pilot-edit",
        )
        self.assertNotIn(sel.PILOT_SUITE, plan["selectedSuites"])

    def test_no_files_detected_widens_fail_safe(self):
        plan = sel.build_plan([])
        self.assertEqual(plan["mode"], "broad")
        self.assertIn("unknown:no-changed-files-detected",
                      plan["broadTriggers"])


class CacheKeyTest(unittest.TestCase):
    def test_identical_key_is_compatible(self):
        result = sel.assess_cache(base_key(), base_key())
        self.assertTrue(result["compatible"])
        self.assertEqual(result["action"], "reuse")

    def test_toolchain_mismatch_rejected(self):
        result = sel.assess_cache(base_key(), base_key(toolchain="rustc 1.80.0"))
        self.assertFalse(result["compatible"])
        self.assertEqual(result["mismatchedAxes"], ["toolchain"])

    def test_profile_mismatch_rejected(self):
        result = sel.assess_cache(base_key(), base_key(profile="release"))
        self.assertFalse(result["compatible"])
        self.assertEqual(result["mismatchedAxes"], ["profile"])

    def test_features_mismatch_rejected(self):
        result = sel.assess_cache(
            base_key(), base_key(features="hosted-postgres")
        )
        self.assertFalse(result["compatible"])
        self.assertEqual(result["mismatchedAxes"], ["features"])

    def test_lockfile_mismatch_rejected(self):
        result = sel.assess_cache(base_key(), base_key(lockfile="b" * 64))
        self.assertFalse(result["compatible"])
        self.assertEqual(result["mismatchedAxes"], ["lockfile"])

    def test_missing_stored_key_rejects_reuse(self):
        result = sel.assess_cache(None, base_key())
        self.assertFalse(result["compatible"])
        self.assertEqual(result["action"], "reject-reuse")

    def test_features_order_normalized(self):
        left = sel.current_cache_key(
            profile="debug", features="b,a", lockfile=Path("/nonexistent"),
            toolchain="rustc test",
        )
        right = sel.current_cache_key(
            profile="debug", features="a,b", lockfile=Path("/nonexistent"),
            toolchain="rustc test",
        )
        self.assertEqual(left["features"], "a,b")
        self.assertTrue(sel.assess_cache(left, right)["compatible"])


class ShadowCompareTest(unittest.TestCase):
    def test_matching_conclusions_pass(self):
        result = sel.compare_shadow(
            {"compat": "pass", sel.PILOT_SUITE: "pass"},
            {"compat": "pass", "workspace-tests": "pass",
             sel.PILOT_SUITE: "pass", "ops-chart": "pass"},
            ["compat", sel.PILOT_SUITE],
        )
        self.assertEqual(result["verdict"], "PASS")
        self.assertEqual(result["unjustifiedOmissions"], [])

    def test_skipped_failure_is_unjustified_omission(self):
        result = sel.compare_shadow(
            {"compat": "pass"},
            {"compat": "pass", "workspace-tests": "fail"},
            ["compat"],
        )
        self.assertEqual(result["verdict"], "FAIL")
        self.assertEqual(result["unjustifiedOmissions"], ["workspace-tests"])

    def test_selected_disagreement_fails(self):
        result = sel.compare_shadow(
            {"compat": "pass"},
            {"compat": "fail"},
            ["compat"],
        )
        self.assertEqual(result["verdict"], "FAIL")
        self.assertEqual(result["selectedDisagreements"], ["compat"])


class EnforceGateTest(unittest.TestCase):
    def write_evidence(self, verdict, **key_overrides):
        tmp = tempfile.NamedTemporaryFile(
            "w", suffix=".json", delete=False, encoding="utf-8"
        )
        json.dump({"verdict": verdict, "cacheKey": base_key(**key_overrides)},
                  tmp)
        tmp.close()
        self.addCleanup(os.unlink, tmp.name)
        return Path(tmp.name)

    def test_enforce_without_evidence_refused(self):
        reason = sel.enforce_refusal(None, base_key())
        self.assertEqual(reason, "no-shadow-evidence-presented")

    def test_enforce_with_passing_evidence_allowed(self):
        path = self.write_evidence("PASS")
        self.assertIsNone(sel.enforce_refusal(path, base_key()))

    def test_enforce_with_failing_evidence_refused(self):
        path = self.write_evidence("FAIL")
        self.assertEqual(
            sel.enforce_refusal(path, base_key()), "shadow-evidence-not-pass"
        )

    def test_enforce_with_stale_cache_key_refused(self):
        path = self.write_evidence("PASS", toolchain="rustc old")
        reason = sel.enforce_refusal(path, base_key())
        self.assertIn("shadow-evidence-key-mismatch:toolchain", reason)


if __name__ == "__main__":
    unittest.main(verbosity=2)
