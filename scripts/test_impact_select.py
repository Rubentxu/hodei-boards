#!/usr/bin/env python3
"""Unit tests for the HDB-126 impact selector (scripts/impact_select.py).

Run with: python3 scripts/test_impact_select.py
"""

import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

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


def compilation_key(**overrides):
    """Fixed compilation key (HDB-129) with a deterministic toolchain."""
    key = sel.current_compilation_key(
        profile="debug", features="", lockfile=Path("/nonexistent"),
        toolchain="rustc 1.99.0 (test)",
    )
    key.update(overrides)
    return key


def acceptance_binding(**overrides):
    """Fixed acceptance binding matching compilation_key()'s environment."""
    binding = sel.build_binding(
        base="base-sha",
        candidate="candidate-sha",
        changed_files=["crates/hodei-boards/src/task_edit_command.rs"],
        selected_suites=["compat", sel.PILOT_SUITE],
        effective_env=compilation_key()["effectiveEnvironment"],
        fingerprint="f" * 64,
    )
    binding.update(overrides)
    return binding


def passing_full_results(**overrides):
    results = {suite: "pass" for suite in sel.PIPELINE_SUITES}
    results[sel.PILOT_SUITE] = "pass"
    results.update(overrides)
    return results


def passing_selected_results(**overrides):
    results = {"compat": "pass", sel.PILOT_SUITE: "pass"}
    results.update(overrides)
    return results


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
        self.assertIn("cargo test --locked --offline -p hodei-boards --test claims",
                      decision["command"])


class QuestionsFamilySelectionTest(unittest.TestCase):
    """HDB-144: the extracted CLI questions family is not the edit pilot."""

    MODULE = "crates/hodei-boards/src/task_questions.rs"
    SUITES = [
        "workspace-tests(hodei-boards::task_questions)",
        "workspace-tests(hodei-boards::decisions_questions)",
    ]

    def test_module_selects_family_binaries_not_pilot(self):
        self.assertNotIn(self.MODULE, sel.PILOT_FILES)
        plan = sel.build_plan([self.MODULE])
        self.assertEqual(plan["mode"], "targeted")
        self.assertEqual(plan["categories"][self.MODULE], "questions-family")
        self.assertEqual(sorted(plan["selectedSuites"]), sorted(self.SUITES))
        self.assertNotIn(sel.PILOT_SUITE, plan["selectedSuites"])
        self.assertNotIn("workspace-tests", plan["selectedSuites"])
        self.assertNotIn("compat", plan["selectedSuites"])
        for suite, binary in (
            (self.SUITES[0], "task_questions"),
            (self.SUITES[1], "decisions_questions"),
        ):
            decision = [d for d in plan["decisions"] if d["suite"] == suite][0]
            self.assertTrue(decision["selected"], suite)
            self.assertEqual(
                decision["command"],
                f"cargo test --locked --offline -p hodei-boards --test {binary}",
                suite,
            )
            self.assertIn(f"questions-family:{self.MODULE}", decision["reasons"])

    def test_module_gate_runs_full_for_every_pipeline_suite(self):
        # Effective consumption stays pilot-only (HDB-141): a targeted
        # questions plan never omits or narrows a pipeline suite.
        plan = sel.build_plan([self.MODULE])
        for suite in sel.PIPELINE_SUITES:
            decision, reason = sel.decide_gate(
                suite, plan, acceptance_binding(), compilation_key(), None
            )
            self.assertEqual(decision, sel.GATE_RUN_FULL, suite)
            self.assertEqual(reason, "non-pilot-selection:targeted", suite)

    def test_mixed_questions_and_cli_widens(self):
        plan = sel.build_plan([self.MODULE, "crates/hodei-boards/src/cli.rs"])
        self.assertEqual(plan["mode"], "broad")
        self.assertEqual(plan["selectedSuites"], sel.PIPELINE_SUITES)
        self.assertEqual(plan["categories"][self.MODULE], "questions-family")
        self.assertNotIn(sel.PILOT_SUITE, plan["selectedSuites"])

    def test_family_test_file_stays_a_single_binary(self):
        plan = sel.build_plan(["crates/hodei-boards/tests/task_questions.rs"])
        self.assertEqual(plan["mode"], "targeted")
        self.assertEqual(plan["selectedSuites"], [self.SUITES[0]])
        self.assertNotIn(sel.PILOT_SUITE, plan["selectedSuites"])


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

    def test_selected_suite_absent_from_selected_results_fails(self):
        # DT-16 minor (closed by HDB-129): a selected suite with no
        # candidate result used to pass silently.
        result = sel.compare_shadow(
            {"compat": "pass"},
            {"compat": "pass", "ops-chart": "pass"},
            ["compat", "ops-chart"],
        )
        self.assertEqual(result["verdict"], "FAIL")
        self.assertEqual(result["missingSelectedSuites"], ["ops-chart"])

    def test_selected_suite_not_run_fails(self):
        result = sel.compare_shadow(
            {"compat": "pass", "ops-chart": "NOT_RUN"},
            {"compat": "pass", "ops-chart": "pass"},
            ["compat", "ops-chart"],
        )
        self.assertEqual(result["verdict"], "FAIL")
        self.assertEqual(result["notRunSuites"], ["ops-chart"])
        self.assertEqual(result["missingSelectedSuites"], [])

    def test_selected_suite_missing_in_full_fails(self):
        result = sel.compare_shadow(
            {"compat": "pass", "ops-chart": "pass"},
            {"compat": "pass"},
            ["compat", "ops-chart"],
        )
        self.assertEqual(result["verdict"], "FAIL")
        self.assertEqual(result["missingFullResults"], ["ops-chart"])


class CompilationSeparationTest(unittest.TestCase):
    """HDB-129: compilation key and acceptance binding are distinct."""

    def test_compilation_key_carries_environment_fingerprint(self):
        key = compilation_key()
        self.assertEqual(
            key["environmentFingerprint"],
            sel.environment_fingerprint(key["effectiveEnvironment"]),
        )
        self.assertTrue(sel.assess_compilation(key, key)["compatible"])

    def test_effective_environment_change_rejects_compilation_not_cache(self):
        with mock.patch.dict(os.environ, {}, clear=True):
            plain = sel.current_compilation_key(
                toolchain="rustc test", lockfile=Path("/nonexistent")
            )
        with mock.patch.dict(
            os.environ, {"RUSTFLAGS": "-C target-cpu=native"}, clear=True
        ):
            flagged = sel.current_compilation_key(
                toolchain="rustc test", lockfile=Path("/nonexistent")
            )
        # The four configuration axes still match (cache reuse)...
        self.assertTrue(sel.assess_cache(plain, flagged)["compatible"])
        # ...but compilation reuse must reject the changed environment.
        result = sel.assess_compilation(plain, flagged)
        self.assertFalse(result["compatible"])
        self.assertEqual(
            result["mismatchedAxes"], ["environmentFingerprint"]
        )

    def test_legacy_stored_key_without_environment_rejected(self):
        result = sel.assess_compilation(base_key(), compilation_key())
        self.assertFalse(result["compatible"])
        self.assertIn("environmentFingerprint", result["mismatchedAxes"])


class CandidateBaseCompareTest(unittest.TestCase):
    """HDB-129 criterion 3: candidate/base rows under one environment."""

    def test_rows_attach_commands_and_results_per_suite(self):
        env = compilation_key()["effectiveEnvironment"]
        result = sel.compare_candidate_base(
            passing_selected_results(),
            passing_full_results(),
            ["compat", sel.PILOT_SUITE],
            candidate_commands={"compat": "candidate compat cmd"},
            base_commands={"compat": "base compat cmd"},
            candidate_environment=env,
            base_environment=env,
        )
        self.assertEqual(result["verdict"], "PASS")
        self.assertTrue(result["sameEnvironment"])
        self.assertEqual(result["notRun"], [])
        rows = {row["suite"]: row for row in result["rows"]}
        self.assertEqual(rows["compat"]["candidateCommand"], "candidate compat cmd")
        self.assertEqual(rows["compat"]["baseCommand"], "base compat cmd")
        self.assertEqual(rows["compat"]["candidateResult"], "pass")
        self.assertEqual(rows["compat"]["baseResult"], "pass")
        self.assertEqual(rows["compat"]["status"], "agree-pass")
        self.assertEqual(rows["ops-chart"]["status"], "reference-pass")
        self.assertEqual(
            rows[sel.PILOT_SUITE]["candidateCommand"], sel.PILOT_COMMAND
        )

    def test_environment_mismatch_fails_comparison(self):
        env = compilation_key()["effectiveEnvironment"]
        other_env = sel.effective_environment(
            toolchain="rustc other", lockfile_digest_value="missing"
        )
        result = sel.compare_candidate_base(
            passing_selected_results(),
            passing_full_results(),
            ["compat", sel.PILOT_SUITE],
            candidate_environment=env,
            base_environment=other_env,
        )
        self.assertEqual(result["verdict"], "FAIL")
        self.assertFalse(result["sameEnvironment"])
        self.assertTrue(result["environmentMismatch"])

    def test_not_run_is_separated_per_side(self):
        result = sel.compare_candidate_base(
            {"compat": "NOT_RUN", sel.PILOT_SUITE: "pass"},
            passing_full_results(compat="NOT_RUN"),
            ["compat", sel.PILOT_SUITE],
        )
        self.assertEqual(result["verdict"], "FAIL")
        self.assertEqual(result["notRunSuites"], ["compat"])
        sides = {(e["suite"], e["side"]) for e in result["notRun"]}
        self.assertIn(("compat", "candidate"), sides)
        self.assertIn(("compat", "base"), sides)
        rows = {row["suite"]: row for row in result["rows"]}
        self.assertEqual(rows["compat"]["status"], "not-run")


class AcceptanceCoverageTest(unittest.TestCase):
    """HDB-129 criterion 2: only positive results cover a suite."""

    def build_evidence(self, selected=None, full=None, **binding_overrides):
        binding = acceptance_binding(**binding_overrides)
        env = binding["effectiveEnvironment"]
        return sel.build_acceptance_evidence(
            binding,
            compilation_key(),
            selected if selected is not None else passing_selected_results(),
            full if full is not None else passing_full_results(),
            ["compat", sel.PILOT_SUITE],
            candidate_environment=env,
            base_environment=env,
        )

    def uncovered_reasons(self, assessment):
        return {item["suite"]: item["reason"] for item in assessment["uncovered"]}

    def test_covers_only_positive_suites(self):
        evidence = self.build_evidence(
            full=passing_full_results(**{"workspace-tests": "fail"})
        )
        assessment = sel.assess_acceptance(
            evidence, acceptance_binding(), compilation_key()
        )
        self.assertIn("compat", assessment["coveredSuites"])
        self.assertIn(sel.PILOT_SUITE, assessment["coveredSuites"])
        self.assertNotIn("workspace-tests", assessment["coveredSuites"])
        self.assertEqual(
            self.uncovered_reasons(assessment)["workspace-tests"], "fail"
        )
        self.assertNotIn("workspace-tests", evidence["coveredSuites"])

    def test_absent_suite_is_not_covered(self):
        full = passing_full_results()
        del full["ops-chart"]
        evidence = self.build_evidence(full=full)
        assessment = sel.assess_acceptance(
            evidence, acceptance_binding(), compilation_key()
        )
        self.assertNotIn("ops-chart", assessment["coveredSuites"])
        self.assertEqual(
            self.uncovered_reasons(assessment)["ops-chart"], "absent"
        )

    def test_not_run_suite_is_not_covered(self):
        evidence = self.build_evidence(
            full=passing_full_results(**{"ops-chart": "NOT_RUN"})
        )
        assessment = sel.assess_acceptance(
            evidence, acceptance_binding(), compilation_key()
        )
        self.assertEqual(
            self.uncovered_reasons(assessment)["ops-chart"], "not-run"
        )
        self.assertEqual(
            [e["suite"] for e in evidence["notRun"] if e["side"] == "base"],
            ["ops-chart"],
        )

    def test_agreed_failure_covers_nothing_despite_pass_verdict(self):
        # Shadow verdict PASS means selected agrees with full; the
        # failing suite is still not positively covered (HDB-129).
        evidence = self.build_evidence(
            selected=passing_selected_results(compat="fail"),
            full=passing_full_results(compat="fail"),
        )
        self.assertEqual(evidence["verdict"], "PASS")
        assessment = sel.assess_acceptance(
            evidence, acceptance_binding(), compilation_key()
        )
        self.assertEqual(self.uncovered_reasons(assessment), {"compat": "fail"})

    def test_legacy_format_covers_nothing(self):
        legacy = {"verdict": "PASS", "cacheKey": base_key()}
        assessment = sel.assess_acceptance(
            legacy, acceptance_binding(), compilation_key()
        )
        self.assertFalse(assessment["formatOk"])
        self.assertEqual(assessment["coveredSuites"], [])


class EnforceGateTest(unittest.TestCase):
    """HDB-129 criteria 1-2 through enforce_refusal (identical toolchain)."""

    def write_evidence(self, binding=None, compilation=None,
                       selected=None, full=None):
        binding = binding if binding is not None else acceptance_binding()
        env = binding["effectiveEnvironment"]
        evidence = sel.build_acceptance_evidence(
            binding,
            compilation if compilation is not None else compilation_key(),
            selected if selected is not None else passing_selected_results(),
            full if full is not None else passing_full_results(),
            ["compat", sel.PILOT_SUITE],
            candidate_environment=env,
            base_environment=env,
        )
        return self.write_raw(evidence), evidence

    def write_raw(self, payload):
        tmp = tempfile.NamedTemporaryFile(
            "w", suffix=".json", delete=False, encoding="utf-8"
        )
        json.dump(payload, tmp)
        tmp.close()
        self.addCleanup(os.unlink, tmp.name)
        return Path(tmp.name)

    def test_enforce_without_evidence_refused(self):
        reason = sel.enforce_refusal(
            None, compilation_key(), acceptance_binding()
        )
        self.assertEqual(reason, "no-shadow-evidence-presented")

    def test_enforce_with_passing_evidence_allowed(self):
        path, _evidence = self.write_evidence()
        self.assertIsNone(
            sel.enforce_refusal(path, compilation_key(), acceptance_binding())
        )

    def test_enforce_with_failing_evidence_refused(self):
        path, _evidence = self.write_evidence(
            selected=passing_selected_results(compat="fail")
        )
        self.assertEqual(
            sel.enforce_refusal(path, compilation_key(), acceptance_binding()),
            "shadow-evidence-not-pass",
        )

    def test_enforce_with_stale_toolchain_refused(self):
        path, _evidence = self.write_evidence(
            compilation=compilation_key(toolchain="rustc old")
        )
        reason = sel.enforce_refusal(
            path, compilation_key(), acceptance_binding()
        )
        self.assertIn("shadow-evidence-key-mismatch:toolchain", reason)

    def test_legacy_format_refused_despite_matching_toolchain(self):
        path = self.write_raw({"verdict": "PASS", "cacheKey": base_key()})
        reason = sel.enforce_refusal(
            path, compilation_key(), acceptance_binding()
        )
        self.assertEqual(reason, "shadow-evidence-format-legacy")

    def test_unsupported_format_refused(self):
        path, evidence = self.write_evidence()
        evidence["format"] = 99
        path = self.write_raw(evidence)
        reason = sel.enforce_refusal(
            path, compilation_key(), acceptance_binding()
        )
        self.assertEqual(reason, "shadow-evidence-format-unsupported:99")

    def test_missing_binding_refused(self):
        path, _evidence = self.write_evidence()
        reason = sel.enforce_refusal(path, compilation_key())
        self.assertEqual(reason, "shadow-evidence-binding-missing")

    def test_other_candidate_refused_with_identical_toolchain(self):
        path, _evidence = self.write_evidence()
        current = acceptance_binding(candidate="other-candidate-sha")
        # Compilation contract identical: only the binding differs.
        self.assertEqual(compilation_key(), compilation_key())
        reason = sel.enforce_refusal(path, compilation_key(), current)
        self.assertEqual(
            reason, "shadow-evidence-binding-mismatch:candidate"
        )

    def test_other_base_refused(self):
        path, _evidence = self.write_evidence()
        current = acceptance_binding(base="other-base-sha")
        reason = sel.enforce_refusal(path, compilation_key(), current)
        self.assertEqual(reason, "shadow-evidence-binding-mismatch:base")

    def test_other_selection_refused(self):
        path, _evidence = self.write_evidence()
        current = acceptance_binding(selectedSuites=["compat"])
        reason = sel.enforce_refusal(path, compilation_key(), current)
        self.assertEqual(
            reason, "shadow-evidence-binding-mismatch:selectedSuites"
        )

    def test_local_change_after_evidence_refused(self):
        # Same candidate revision, same toolchain: editing a changed
        # file after the evidence was produced changes only the
        # change fingerprint, and that alone must refuse omission.
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            rel = "crates/hodei-boards/src/task_edit_command.rs"
            target = repo / rel
            target.parent.mkdir(parents=True)
            target.write_text("pub fn edit_v1() {}\n", encoding="utf-8")
            env = compilation_key()["effectiveEnvironment"]
            before = sel.build_binding(
                base="base-sha", candidate="candidate-sha",
                changed_files=[rel], selected_suites=["compat"],
                effective_env=env, repo=repo,
            )
            path, _evidence = self.write_evidence(binding=before)
            target.write_text("pub fn edit_v2() {}\n", encoding="utf-8")
            after = sel.build_binding(
                base="base-sha", candidate="candidate-sha",
                changed_files=[rel], selected_suites=["compat"],
                effective_env=env, repo=repo,
            )
            self.assertNotEqual(
                before["changeFingerprint"], after["changeFingerprint"]
            )
            reason = sel.enforce_refusal(path, compilation_key(), after)
        self.assertEqual(
            reason, "shadow-evidence-binding-mismatch:changeFingerprint"
        )

    def test_not_covered_suite_refused_with_reason(self):
        path, evidence = self.write_evidence()
        evidence["suites"]["ops-chart"]["result"] = "NOT_RUN"
        path = self.write_raw(evidence)
        reason = sel.enforce_refusal(
            path, compilation_key(), acceptance_binding()
        )
        self.assertEqual(
            reason, "shadow-evidence-not-covered:ops-chart:not-run"
        )


def run_git(repo: Path, *args: str) -> subprocess.CompletedProcess:
    # cwd=repo: commit hooks that inspect the repository need it.
    return subprocess.run(
        ["git", *args], cwd=str(repo), check=True,
        capture_output=True, text=True,
    )


class ChangeProvidersTest(unittest.TestCase):
    """HDB-131: local / PR / agent-branch providers against real repos."""

    def setUp(self):
        # Ambient selector env must not leak into provider tests.
        patcher = mock.patch.dict(
            os.environ, {"HDB126_CHANGED_FILES": "", "HDB131_BASE": ""}
        )
        patcher.start()
        self.addCleanup(patcher.stop)
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.repo = self.make_repo("repo")

    def make_repo(self, name):
        repo = self.root / name
        repo.mkdir(parents=True)
        run_git(repo, "init", "-b", "main", ".")
        run_git(repo, "config", "user.email", "test@example.invalid")
        run_git(repo, "config", "user.name", "Selector Test")
        run_git(repo, "config", "commit.gpgsign", "false")
        return repo

    def write(self, repo, rel, text="content\n"):
        path = repo / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def commit_all(self, repo, message):
        run_git(repo, "add", "-A")
        run_git(repo, "commit", "-m", message)

    def build_feature_branch(self):
        """Base on main, then two commits on feature-x: rename + delete."""
        self.write(self.repo, "old name.rs", "pub fn old() {}\n")
        self.write(self.repo, "gone.rs", "pub fn gone() {}\n")
        self.write(self.repo, "keep.rs", "pub fn keep() {}\n")
        self.write(self.repo, "pending.rs", "pub fn pending() {}\n")
        self.write(self.repo, "dir with space/inner.rs", "pub fn inner() {}\n")
        self.commit_all(self.repo, "test: base")
        base_sha = run_git(self.repo, "rev-parse", "HEAD").stdout.strip()
        run_git(self.repo, "checkout", "-b", "feature-x")
        self.write(self.repo, "keep.rs", "pub fn keep_v2() {}\n")
        self.write(self.repo, "dir with space/inner.rs", "pub fn inner_v2() {}\n")
        self.commit_all(self.repo, "test: first feature commit")
        run_git(self.repo, "mv", "old name.rs", "new name.rs")
        run_git(self.repo, "rm", "--quiet", "gone.rs")
        run_git(self.repo, "commit", "-m", "test: rename and delete")
        return base_sha

    def provider(self, resolution, name):
        return next(p for p in resolution["providers"] if p["name"] == name)

    def test_clean_branch_two_commits_rename_and_delete(self):
        base_sha = self.build_feature_branch()
        resolution = sel.resolve_changed_files(
            [], repo=self.repo, base_ref="main", provider="agent"
        )
        agent = self.provider(resolution, "agent")
        self.assertEqual(agent["status"], "ok")
        self.assertEqual(agent["baseRef"], "main")
        self.assertEqual(agent["mergeBase"], base_sha)
        # Original and final rename paths, the deletion, modifications.
        expected = {
            "keep.rs", "dir with space/inner.rs",
            "old name.rs", "new name.rs", "gone.rs",
        }
        self.assertTrue(expected.issubset(set(agent["files"])), agent["files"])
        self.assertEqual(self.provider(resolution, "local")["files"], [])
        self.assertEqual(resolution["broadTriggers"], [])

    def test_auto_unions_committed_with_staged_pending_untracked(self):
        self.build_feature_branch()
        self.write(self.repo, "keep.rs", "pub fn keep_v3() {}\n")  # pending
        self.write(self.repo, "pending.rs", "pub fn pending_v2() {}\n")
        run_git(self.repo, "add", "pending.rs")  # staged
        self.write(self.repo, "brand new.rs", "pub fn new() {}\n")  # untracked
        (self.repo / "dir with space" / "inner.rs").unlink()  # pending delete
        resolution = sel.resolve_changed_files(
            [], repo=self.repo, base_ref="main", provider="auto"
        )
        self.assertEqual(
            [p["name"] for p in resolution["providers"]], ["agent", "local"]
        )
        expected = {
            "keep.rs", "old name.rs", "new name.rs", "gone.rs",
            "pending.rs", "brand new.rs", "dir with space/inner.rs",
        }
        self.assertTrue(
            expected.issubset(set(resolution["files"])), resolution["files"]
        )
        self.assertEqual(resolution["broadTriggers"], [])

    def test_local_provider_staged_rename_pending_delete_untracked(self):
        self.write(self.repo, "old name.rs", "pub fn old() {}\n")
        self.write(self.repo, "gone.rs", "pub fn gone() {}\n")
        self.commit_all(self.repo, "test: base")
        run_git(self.repo, "mv", "old name.rs", "staged new.rs")
        (self.repo / "gone.rs").unlink()
        self.write(self.repo, "loose file.rs", "pub fn loose() {}\n")
        local = sel.local_changes(self.repo)
        self.assertEqual(local["status"], "ok")
        expected = {"old name.rs", "staged new.rs", "gone.rs", "loose file.rs"}
        self.assertTrue(expected.issubset(set(local["files"])), local["files"])

    def test_pr_provider_uses_merge_base_not_base_tip(self):
        base_sha = self.build_feature_branch()
        run_git(self.repo, "checkout", "main")
        self.write(self.repo, "main only.rs", "pub fn main_only() {}\n")
        self.commit_all(self.repo, "test: main advances")
        run_git(self.repo, "checkout", "feature-x")
        resolution = sel.resolve_changed_files(
            [], repo=self.repo, base_ref="main", provider="pr"
        )
        pr = self.provider(resolution, "pr")
        self.assertEqual(pr["status"], "ok")
        self.assertEqual(pr["mergeBase"], base_sha)
        self.assertIn("keep.rs", pr["files"])
        self.assertNotIn("main only.rs", pr["files"])

    def test_two_worktrees_share_commits_but_isolate_local_work(self):
        self.build_feature_branch()
        wt2 = self.root / "wt2"
        run_git(self.repo, "worktree", "add", "--detach", str(wt2), "HEAD")
        self.write(self.repo, "pending.rs", "pub fn pending_dirty() {}\n")
        self.write(wt2, "wt2 only.rs", "pub fn wt2() {}\n")
        first = sel.resolve_changed_files(
            [], repo=self.repo, base_ref="main", provider="agent"
        )
        second = sel.resolve_changed_files(
            [], repo=wt2, base_ref="main", provider="agent"
        )
        # Committed branch work is visible from both worktrees.
        self.assertIn("new name.rs", first["files"])
        self.assertIn("new name.rs", second["files"])
        # Uncommitted work stays with its own worktree.
        self.assertIn("pending.rs", first["files"])
        self.assertNotIn("pending.rs", second["files"])
        self.assertIn("wt2 only.rs", second["files"])
        self.assertNotIn("wt2 only.rs", first["files"])

    def test_missing_base_ref_widens_with_motive(self):
        self.build_feature_branch()
        self.write(self.repo, "brand new.rs", "pub fn new() {}\n")
        resolution = sel.resolve_changed_files(
            [], repo=self.repo, base_ref="no-such-ref", provider="agent"
        )
        agent = self.provider(resolution, "agent")
        self.assertEqual(agent["status"], "failed")
        self.assertEqual(
            agent["reason"], "provider-base-missing:agent:no-such-ref"
        )
        self.assertEqual(self.provider(resolution, "local")["status"], "ok")
        plan = sel.build_plan(resolution["files"], resolution["broadTriggers"])
        self.assertEqual(plan["mode"], "broad")
        self.assertEqual(plan["selectedSuites"], sel.PIPELINE_SUITES)
        self.assertIn(
            "provider-base-missing:agent:no-such-ref", plan["broadTriggers"]
        )

    def test_no_merge_base_widens_with_motive(self):
        self.write(self.repo, "base.rs", "pub fn base() {}\n")
        self.commit_all(self.repo, "test: base")
        run_git(self.repo, "checkout", "--orphan", "orphan")
        run_git(self.repo, "rm", "-rf", "--quiet", ".")
        self.write(self.repo, "other.rs", "pub fn other() {}\n")
        self.commit_all(self.repo, "test: orphan root")
        resolution = sel.resolve_changed_files(
            [], repo=self.repo, base_ref="main", provider="agent"
        )
        agent = self.provider(resolution, "agent")
        self.assertEqual(agent["status"], "failed")
        self.assertTrue(
            agent["reason"].startswith(
                "provider-base-missing:agent:no-merge-base-with-main"
            ),
            agent["reason"],
        )
        plan = sel.build_plan(resolution["files"], resolution["broadTriggers"])
        self.assertEqual(plan["mode"], "broad")

    def test_shallow_clone_widens_with_motive(self):
        self.build_feature_branch()
        clone = self.root / "shallow"
        subprocess.run(
            ["git", "clone", "--depth", "1", "--branch", "feature-x",
             f"file://{self.repo}", str(clone)],
            cwd=str(self.root), check=True, capture_output=True, text=True,
        )
        resolution = sel.resolve_changed_files(
            [], repo=clone, base_ref="main", provider="agent"
        )
        agent = self.provider(resolution, "agent")
        self.assertEqual(agent["status"], "failed")
        self.assertTrue(agent["shallow"])
        self.assertTrue(
            agent["reason"].startswith("provider-shallow-clone:agent:"),
            agent["reason"],
        )
        plan = sel.build_plan(resolution["files"], resolution["broadTriggers"])
        self.assertEqual(plan["mode"], "broad")
        self.assertEqual(plan["selectedSuites"], sel.PIPELINE_SUITES)

    def test_git_failure_widens_with_motive(self):
        plain = self.root / "not-a-repo"
        plain.mkdir()
        for target in (plain, self.root / "missing-dir"):
            resolution = sel.resolve_changed_files(
                [], repo=target, base_ref="main", provider="auto"
            )
            self.assertTrue(resolution["broadTriggers"], target)
            self.assertTrue(
                all(
                    trigger.startswith("provider-git-failed:")
                    for trigger in resolution["broadTriggers"]
                ),
                resolution["broadTriggers"],
            )
            plan = sel.build_plan(
                resolution["files"], resolution["broadTriggers"]
            )
            self.assertEqual(plan["mode"], "broad")
            self.assertEqual(plan["selectedSuites"], sel.PIPELINE_SUITES)

    def test_explicit_files_skip_git_providers(self):
        resolution = sel.resolve_changed_files(
            ["a.rs,b.rs"], repo=self.root / "missing-dir"
        )
        self.assertEqual(resolution["files"], ["a.rs", "b.rs"])
        self.assertEqual(resolution["providers"][0]["name"], "explicit")
        self.assertEqual(resolution["broadTriggers"], [])

    def test_env_changed_files_skip_git_providers(self):
        with mock.patch.dict(os.environ, {"HDB126_CHANGED_FILES": "env.rs"}):
            resolution = sel.resolve_changed_files(
                [], repo=self.root / "missing-dir"
            )
        self.assertEqual(resolution["files"], ["env.rs"])
        self.assertEqual(resolution["providers"][0]["name"], "env")

    def test_derive_changed_files_compatibility_wrapper(self):
        self.build_feature_branch()
        files = sel.derive_changed_files(
            [], repo=self.repo, base_ref="main", provider="agent"
        )
        self.assertIn("old name.rs", files)
        self.assertIn("new name.rs", files)

    def test_plan_json_reports_providers(self):
        base_sha = self.build_feature_branch()
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            rc = sel.main([
                "plan", "--repo", str(self.repo), "--provider", "agent",
                "--base", "main", "--json",
            ])
        self.assertEqual(rc, 0)
        payload = json.loads(buffer.getvalue())
        self.assertEqual(
            [p["name"] for p in payload["providers"]], ["agent", "local"]
        )
        self.assertEqual(payload["providers"][0]["mergeBase"], base_sha)

    def test_plan_text_reports_failure_motive_and_broad(self):
        self.build_feature_branch()
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            rc = sel.main([
                "plan", "--repo", str(self.repo), "--provider", "agent",
                "--base", "no-such-ref",
            ])
        self.assertEqual(rc, 0)
        text = buffer.getvalue()
        self.assertIn("selection=broad", text)
        self.assertIn(
            "PROVIDER agent status=failed "
            "reason=provider-base-missing:agent:no-such-ref",
            text,
        )
        self.assertIn(
            "BROAD-TRIGGER provider-base-missing:agent:no-such-ref", text
        )


class EnforceCliTest(unittest.TestCase):
    """HDB-129 end to end: shadow-compare evidence binds plan --enforce."""

    def setUp(self):
        patcher = mock.patch.dict(
            os.environ, {"HDB126_CHANGED_FILES": "", "HDB131_BASE": ""}
        )
        patcher.start()
        self.addCleanup(patcher.stop)
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        run_git(self.repo, "init", "-b", "main", ".")
        run_git(self.repo, "config", "user.email", "test@example.invalid")
        run_git(self.repo, "config", "user.name", "Selector Test")
        run_git(self.repo, "config", "commit.gpgsign", "false")
        pilot = self.repo / "crates/hodei-boards/src/task_edit_command.rs"
        pilot.parent.mkdir(parents=True)
        pilot.write_text("pub fn edit_v1() {}\n", encoding="utf-8")
        run_git(self.repo, "add", "-A")
        run_git(self.repo, "commit", "-m", "test: base")
        run_git(self.repo, "checkout", "-b", "feature-x")
        pilot.write_text("pub fn edit_v2() {}\n", encoding="utf-8")
        run_git(self.repo, "add", "-A")
        run_git(self.repo, "commit", "-m", "test: pilot change")
        self.selected = self.root / "selected.json"
        self.full = self.root / "full.json"
        self.selected.write_text(
            json.dumps(passing_selected_results()), encoding="utf-8"
        )
        self.full.write_text(
            json.dumps(passing_full_results()), encoding="utf-8"
        )
        self.evidence_path = self.root / "evidence.json"

    def run_shadow_compare(self):
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            rc = sel.main([
                "shadow-compare", "--repo", str(self.repo),
                "--base", "main", "--provider", "agent",
                "--selected-results", str(self.selected),
                "--full-results", str(self.full),
                "--out", str(self.evidence_path),
            ])
        return rc, buffer.getvalue()

    def run_plan_enforce(self, *extra):
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            rc = sel.main([
                "plan", "--repo", str(self.repo), "--provider", "agent",
                "--base", "main", "--enforce",
                "--shadow-evidence", str(self.evidence_path),
                *extra,
            ])
        return rc, buffer.getvalue()

    def test_shadow_compare_writes_format2_evidence(self):
        rc, text = self.run_shadow_compare()
        self.assertEqual(rc, 0, text)
        self.assertIn("SHADOW verdict=PASS", text)
        self.assertIn("SHADOW sameEnvironment=True", text)
        evidence = json.loads(self.evidence_path.read_text(encoding="utf-8"))
        self.assertEqual(evidence["format"], 2)
        self.assertEqual(evidence["binding"]["selectedSuites"],
                         sorted(["compat", sel.PILOT_SUITE]))
        self.assertEqual(
            evidence["suites"]["compat"]["command"], sel.SUITE_COMMANDS["compat"]
        )
        self.assertEqual(evidence["suites"][sel.PILOT_SUITE]["candidateResult"],
                         "pass")
        self.assertEqual(evidence["notRun"], [])
        self.assertIn("ops-chart", evidence["coveredSuites"])

    def test_enforce_ok_only_for_exact_candidate(self):
        rc, text = self.run_shadow_compare()
        self.assertEqual(rc, 0, text)
        rc, text = self.run_plan_enforce()
        self.assertEqual(rc, 0, text)
        self.assertIn("ENFORCE-OK", text)
        rc, text = self.run_plan_enforce(
            "--candidate-revision", "0" * 40
        )
        self.assertEqual(rc, 3, text)
        self.assertIn(
            "ENFORCE-REFUSED shadow-evidence-binding-mismatch:candidate",
            text,
        )


class ValidationResultDecisionTest(unittest.TestCase):
    """HDB-140: observed result and execution decision are separate."""

    def boundary_fixture(self):
        path = (
            Path(__file__).resolve().parent
            / "fixtures"
            / "hdb140-boundary.json"
        )
        return json.loads(path.read_text(encoding="utf-8"))

    def build_evidence(self, selected=None, full=None):
        binding = acceptance_binding()
        env = binding["effectiveEnvironment"]
        return sel.build_acceptance_evidence(
            binding,
            compilation_key(),
            selected if selected is not None else passing_selected_results(),
            full if full is not None else passing_full_results(),
            ["compat", sel.PILOT_SUITE],
            candidate_environment=env,
            base_environment=env,
        )

    def decisions_by_suite(self, assessment):
        return {
            item["suite"]: (item["result"], item["decision"])
            for item in assessment["decisions"]
        }

    def test_decision_is_exhaustive_and_matches_shared_fixture(self):
        fixture = self.boundary_fixture()
        cases = fixture["validation"]["cases"]
        self.assertEqual(
            {case["result"] for case in cases},
            {"PASS", "FAIL", "NOT_RUN", "INCONCLUSIVE"},
        )
        for case in cases:
            result = sel.ValidationResult(case["result"])
            self.assertEqual(
                sel.decide_execution(result).value, case["decision"], case
            )
        self.assertEqual(
            {member.name for member in sel.ValidationResult},
            {"PASS", "FAIL", "NOT_RUN", "INCONCLUSIVE"},
        )
        for member in sel.ValidationResult:
            self.assertIsInstance(
                sel.decide_execution(member), sel.ExecutionDecision
            )

    def test_result_parsing_and_serialization_round_trip(self):
        for member in sel.ValidationResult:
            payload = json.dumps({"result": member.value})
            restored = sel.ValidationResult.from_raw(
                json.loads(payload)["result"]
            )
            self.assertEqual(restored, member, payload)
        aliases = {
            "pass": sel.ValidationResult.PASS,
            "ok": sel.ValidationResult.PASS,
            "FAIL": sel.ValidationResult.FAIL,
            "failed": sel.ValidationResult.FAIL,
            "NOT_RUN": sel.ValidationResult.NOT_RUN,
            "not-run": sel.ValidationResult.NOT_RUN,
            "skipped": sel.ValidationResult.NOT_RUN,
        }
        for raw, expected in aliases.items():
            self.assertEqual(sel.ValidationResult.from_raw(raw), expected, raw)
        for raw in (None, "", "unknown", "absent", "garbage"):
            self.assertEqual(
                sel.ValidationResult.from_raw(raw),
                sel.ValidationResult.INCONCLUSIVE,
                repr(raw),
            )
        with self.assertRaises(TypeError):
            sel.decide_execution("PASS")

    def test_stored_verdict_reading_is_strict(self):
        self.assertEqual(
            sel.ValidationResult.from_verdict("PASS"),
            sel.ValidationResult.PASS,
        )
        self.assertEqual(
            sel.ValidationResult.from_verdict("NOT_RUN"),
            sel.ValidationResult.NOT_RUN,
        )
        for raw in ("pass", "ok", "PASS ", None, ""):
            self.assertEqual(
                sel.ValidationResult.from_verdict(raw),
                sel.ValidationResult.INCONCLUSIVE,
                repr(raw),
            )

    def test_assess_emits_result_and_decision_per_suite(self):
        full = passing_full_results(
            **{"workspace-tests": "fail", "ops-chart": "NOT_RUN"}
        )
        del full["ops-image"]
        evidence = self.build_evidence(full=full)
        assessment = sel.assess_acceptance(
            evidence, acceptance_binding(), compilation_key()
        )
        decisions = self.decisions_by_suite(assessment)
        self.assertEqual(decisions["compat"], ("PASS", "omit"))
        self.assertEqual(decisions["workspace-tests"], ("FAIL", "widen"))
        self.assertEqual(decisions["ops-chart"], ("NOT_RUN", "execute"))
        self.assertEqual(decisions["ops-image"], ("INCONCLUSIVE", "widen"))
        self.assertEqual(
            set(decisions),
            set(sel.PIPELINE_SUITES) | {sel.PILOT_SUITE},
        )

    def test_previous_format2_evidence_is_decided_without_decision_fields(self):
        # Evidence produced before HDB-140 stores results and the
        # verdict only; assessment derives the same decisions.
        evidence = self.build_evidence()
        self.assertNotIn("decisions", evidence)
        self.assertEqual(evidence["format"], 2)
        assessment = sel.assess_acceptance(
            evidence, acceptance_binding(), compilation_key()
        )
        self.assertTrue(assessment["bindingMatches"])
        self.assertEqual(assessment["uncovered"], [])
        for _suite, (_result, decision) in self.decisions_by_suite(
            assessment
        ).items():
            self.assertEqual(decision, "omit")

    def test_legacy_evidence_decides_inconclusive_widen(self):
        legacy = {"verdict": "PASS", "cacheKey": base_key()}
        assessment = sel.assess_acceptance(
            legacy, acceptance_binding(), compilation_key()
        )
        self.assertFalse(assessment["formatOk"])
        for _suite, (result, decision) in self.decisions_by_suite(
            assessment
        ).items():
            self.assertEqual(
                (result, decision), ("INCONCLUSIVE", "widen")
            )

    def test_enforce_refuses_every_non_omit_verdict(self):
        for verdict in ("FAIL", "NOT_RUN", "pass", "ok", None):
            evidence = self.build_evidence()
            if verdict is None:
                del evidence["verdict"]
            else:
                evidence["verdict"] = verdict
            tmp = tempfile.NamedTemporaryFile(
                "w", suffix=".json", delete=False, encoding="utf-8"
            )
            json.dump(evidence, tmp)
            tmp.close()
            self.addCleanup(os.unlink, tmp.name)
            self.assertEqual(
                sel.enforce_refusal(
                    Path(tmp.name), compilation_key(), acceptance_binding()
                ),
                "shadow-evidence-not-pass",
                verdict,
            )


class GateDecisionTest(unittest.TestCase):
    """HDB-141: effective consumption only for the accredited pilot.

    decide_gate is the per-suite decision pipeline.kts branches on:
    omit-justified only when bound format-2 evidence passes the
    enforce gate for this exact pilot change; every uncertainty
    (absent/rejected evidence, binding mismatch, broad plan,
    provider motive, non-pilot target, forced full) runs full.
    """

    PILOT_FILE = "crates/hodei-boards/src/task_edit_command.rs"

    def pilot_plan(self):
        return sel.build_plan([self.PILOT_FILE])

    def write_evidence(self, binding=None, selected=None, full=None):
        binding = binding if binding is not None else acceptance_binding()
        env = binding["effectiveEnvironment"]
        evidence = sel.build_acceptance_evidence(
            binding,
            compilation_key(),
            selected if selected is not None else passing_selected_results(),
            full if full is not None else passing_full_results(),
            ["compat", sel.PILOT_SUITE],
            candidate_environment=env,
            base_environment=env,
        )
        tmp = tempfile.NamedTemporaryFile(
            "w", suffix=".json", delete=False, encoding="utf-8"
        )
        json.dump(evidence, tmp)
        tmp.close()
        self.addCleanup(os.unlink, tmp.name)
        return Path(tmp.name), evidence

    def gate_all(self, plan, binding, evidence_path, force_full=False):
        return {
            suite: sel.decide_gate(
                suite, plan, binding, compilation_key(),
                evidence_path, force_full=force_full,
            )
            for suite in list(sel.PIPELINE_SUITES) + [sel.PILOT_SUITE]
        }

    def test_absent_evidence_executes_full_for_every_suite(self):
        decisions = self.gate_all(self.pilot_plan(), acceptance_binding(), None)
        for suite, (decision, reason) in decisions.items():
            self.assertEqual(decision, sel.GATE_RUN_FULL, suite)
            self.assertEqual(
                reason, "uncertainty:no-shadow-evidence-presented", suite
            )

    def test_accredited_pilot_omits_evidence_covered_suites(self):
        path, _evidence = self.write_evidence()
        decisions = self.gate_all(
            self.pilot_plan(), acceptance_binding(), path
        )
        self.assertEqual(
            decisions["compat"],
            (sel.GATE_RUN_SELECTED, "pilot-accredited:selected"),
        )
        self.assertEqual(
            decisions["workspace-tests"],
            (sel.GATE_RUN_PILOT_SUBSET, "pilot-accredited:narrowed-to-pilot"),
        )
        self.assertEqual(
            decisions[sel.PILOT_SUITE],
            (sel.GATE_RUN_PILOT_SUBSET, "pilot-accredited:selected-pilot"),
        )
        for suite in (
            "contracts", "release-build", "binary-identity",
            "ops-chart", "ops-image",
        ):
            self.assertEqual(
                decisions[suite],
                (sel.GATE_OMIT_JUSTIFIED, "pilot-accredited:evidence-covered"),
                suite,
            )

    def test_force_full_overrides_accredited_pilot(self):
        path, _evidence = self.write_evidence()
        decisions = self.gate_all(
            self.pilot_plan(), acceptance_binding(), path, force_full=True
        )
        for suite, (decision, reason) in decisions.items():
            self.assertEqual(decision, sel.GATE_RUN_FULL, suite)
            self.assertEqual(reason, "forced-full-suite", suite)
        with mock.patch.dict(os.environ, {"HDB141_FORCE_FULL": "1"}):
            self.assertTrue(sel.force_full_requested())
        with mock.patch.dict(os.environ, {"HDB141_FORCE_FULL": "0"}):
            self.assertFalse(sel.force_full_requested())

    def test_binding_mismatch_returns_immediately_to_full(self):
        path, _evidence = self.write_evidence()
        current = acceptance_binding(candidate="other-candidate-sha")
        decisions = self.gate_all(self.pilot_plan(), current, path)
        for suite, (decision, reason) in decisions.items():
            self.assertEqual(decision, sel.GATE_RUN_FULL, suite)
            self.assertEqual(
                reason,
                "uncertainty:shadow-evidence-binding-mismatch:candidate",
                suite,
            )

    def test_broad_plan_and_provider_motive_execute_full(self):
        path, _evidence = self.write_evidence()
        broad = sel.build_plan(["mystery/file.bin"])
        decision, reason = sel.decide_gate(
            "contracts", broad, acceptance_binding(),
            compilation_key(), path,
        )
        self.assertEqual(decision, sel.GATE_RUN_FULL)
        self.assertTrue(reason.startswith("broad-coverage:unknown:"), reason)
        # A provider failure motive widens even a pilot file list.
        widened = sel.build_plan(
            [self.PILOT_FILE], ["provider-git-failed:simulated"]
        )
        decision, reason = sel.decide_gate(
            "contracts", widened, acceptance_binding(),
            compilation_key(), path,
        )
        self.assertEqual(decision, sel.GATE_RUN_FULL)
        self.assertIn("provider-git-failed:simulated", reason)

    def test_non_pilot_target_executes_full(self):
        path, _evidence = self.write_evidence()
        plan = sel.build_plan(["crates/hodei-boards/tests/claims.rs"])
        self.assertEqual(plan["mode"], "targeted")
        decision, reason = sel.decide_gate(
            "contracts", plan, acceptance_binding(),
            compilation_key(), path,
        )
        self.assertEqual(
            (decision, reason),
            (sel.GATE_RUN_FULL, "non-pilot-selection:targeted"),
        )

    def test_shadow_pilot_vs_total_blocks_unjustified_omission(self):
        # AC1: same change and environment, pilot vs total. Matching
        # conclusions authorize the gate; one unjustified omission
        # (failure skipped by the pilot selection) blocks it.
        matched = sel.compare_shadow(
            passing_selected_results(),
            passing_full_results(),
            ["compat", sel.PILOT_SUITE],
        )
        self.assertEqual(matched["verdict"], "PASS")
        self.assertEqual(matched["unjustifiedOmissions"], [])
        self.assertEqual(matched["selectedDisagreements"], [])
        path, _evidence = self.write_evidence()
        decision, _reason = sel.decide_gate(
            "contracts", self.pilot_plan(), acceptance_binding(),
            compilation_key(), path,
        )
        self.assertEqual(decision, sel.GATE_OMIT_JUSTIFIED)
        # Pilot omits workspace-tests full while the total run fails
        # it: that omission is unjustified, verdict FAIL, and the
        # gate must widen every suite back to full coverage.
        blocked = sel.compare_shadow(
            passing_selected_results(),
            passing_full_results(**{"workspace-tests": "fail"}),
            ["compat", sel.PILOT_SUITE],
        )
        self.assertEqual(blocked["verdict"], "FAIL")
        self.assertIn("workspace-tests", blocked["unjustifiedOmissions"])
        bad_path, _bad = self.write_evidence(
            full=passing_full_results(**{"workspace-tests": "fail"})
        )
        decisions = self.gate_all(
            self.pilot_plan(), acceptance_binding(), bad_path
        )
        for suite, (gate_decision, _reason) in decisions.items():
            self.assertEqual(gate_decision, sel.GATE_RUN_FULL, suite)

    def run_gate_cli(self, *extra_args):
        env = {
            key: value
            for key, value in os.environ.items()
            if key not in (
                "HDB141_FORCE_FULL", "HDB141_SHADOW_EVIDENCE",
                "HDB126_CHANGED_FILES", "HDB131_BASE",
            )
        }
        return subprocess.run(
            [
                sys.executable,
                str(Path(__file__).resolve().parent / "impact_select.py"),
                "gate",
                *extra_args,
            ],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )

    def test_gate_cli_absent_evidence_prints_run_full_line(self):
        # Isolate the default evidence path: an accredited demo may
        # leave target/hdb141-evidence.json present, and this test
        # must still observe the truly-absent default.
        default_evidence = sel.DEFAULT_GATE_EVIDENCE
        if default_evidence.is_file():
            backup = default_evidence.with_suffix(".json.test-backup")
            default_evidence.rename(backup)
            self.addCleanup(backup.rename, default_evidence)
        completed = self.run_gate_cli(
            "--suite", "contracts", "--files", self.PILOT_FILE,
            "--base-revision", "base-sha",
            "--candidate-revision", "candidate-sha",
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        lines = completed.stdout.strip().splitlines()
        self.assertEqual(len(lines), 1, completed.stdout)
        self.assertEqual(
            lines[0],
            "HDB141-GATE suite=contracts decision=run-full "
            "reason=uncertainty:no-shadow-evidence-presented",
        )

    def test_gate_cli_accredited_pilot_and_force_full(self):
        # End to end through the real CLI resolution (real toolchain
        # and real file fingerprint), as pipeline.kts invokes it.
        root = Path(__file__).resolve().parents[1]
        key = sel.current_compilation_key(profile="debug", features="")
        binding = sel.build_binding(
            base="base-sha",
            candidate="candidate-sha",
            changed_files=[self.PILOT_FILE],
            selected_suites=["compat", sel.PILOT_SUITE],
            effective_env=key["effectiveEnvironment"],
            repo=root,
        )
        env = key["effectiveEnvironment"]
        evidence = sel.build_acceptance_evidence(
            binding,
            key,
            passing_selected_results(),
            passing_full_results(),
            ["compat", sel.PILOT_SUITE],
            candidate_environment=env,
            base_environment=env,
        )
        tmp = tempfile.NamedTemporaryFile(
            "w", suffix=".json", delete=False, encoding="utf-8"
        )
        json.dump(evidence, tmp)
        tmp.close()
        self.addCleanup(os.unlink, tmp.name)
        common = [
            "--files", self.PILOT_FILE,
            "--base-revision", "base-sha",
            "--candidate-revision", "candidate-sha",
            "--shadow-evidence", tmp.name,
        ]
        omitted = self.run_gate_cli("--suite", "contracts", *common)
        self.assertEqual(omitted.returncode, 0, omitted.stderr)
        self.assertIn("decision=omit-justified", omitted.stdout)
        narrowed = self.run_gate_cli("--suite", "workspace-tests", *common)
        self.assertEqual(narrowed.returncode, 0, narrowed.stderr)
        self.assertIn("decision=run-pilot-subset", narrowed.stdout)
        forced = self.run_gate_cli(
            "--suite", "contracts", "--force-full", *common
        )
        self.assertEqual(forced.returncode, 0, forced.stderr)
        self.assertIn("decision=run-full", forced.stdout)
        self.assertIn("reason=forced-full-suite", forced.stdout)


class PipelineGuardConsumptionTest(unittest.TestCase):
    """HDB-141 regression: pipeline.kts guards consume the gate line.

    decide_gate correctly answers ``decision=run-full`` for a broad
    unknown plan, but the reason embeds the changed path
    (``broad-coverage:unknown:<path>``). A path named
    ``decision=omit-justified.rs`` therefore puts the crafted token
    inside the reason of a run-full line. The guards used to match
    ``*decision=omit-justified*`` anywhere in the line, so such a
    path omitted or narrowed a delivery stage with no accredited
    evidence at all. These tests extract the real ``sh(...)`` guard
    of every delivery stage from pipeline.kts, unescape the Kotlin
    string, and execute it in ``sh -c`` against the real gate CLI
    (changed files fed through ``$HDB126_CHANGED_FILES``). Only the
    heavy stage payloads are replaced by echo markers after
    asserting they are present, so the decision capture and the
    case-pattern consumption under test stay byte-identical to
    pipeline.kts.
    """

    GUARD_SUITES = (
        "compat",
        "contracts",
        "workspace-tests",
        "release-build",
        "binary-identity",
        "ops-chart",
        "ops-image",
    )
    PILOT_FILE = "crates/hodei-boards/src/task_edit_command.rs"
    NARROWED_COMMAND = (
        "cargo test --locked --offline -p hodei-boards --test task_edit_command "
        "--test task_content_edit --test cli"
    )

    def repo_root(self):
        return Path(__file__).resolve().parents[1]

    def extract_guard(self, suite):
        text = (self.repo_root() / "pipeline.kts").read_text(
            encoding="utf-8"
        )
        stage_at = text.index(f'stage("{suite}")')
        index = text.index('sh("', stage_at) + len('sh("')
        chars = []
        while index < len(text):
            char = text[index]
            if char == "\\":
                chars.append(text[index + 1])
                index += 2
                continue
            if char == '"':
                break
            chars.append(char)
            index += 1
        else:  # pragma: no cover - malformed pipeline.kts
            self.fail(f"unterminated sh string for stage {suite}")
        script = "".join(chars)
        self.assertIn(
            f"scripts/impact_select.py gate --suite {suite}", script
        )
        self.assertIn('case "$decision" in', script)
        return script

    def stubbed_guard(self, suite):
        script = self.extract_guard(suite)
        head, separator, tail = script.rpartition(";; *)")
        self.assertTrue(separator, f"no fallthrough branch for {suite}")
        self.assertIn(";; esac", tail)
        self.assertTrue(
            tail.split(";; esac")[0].strip(),
            f"empty fallthrough payload for {suite}",
        )
        script = head + separator + " echo GUARD-FULL-EXECUTED;; esac"
        if suite == "workspace-tests":
            self.assertIn(self.NARROWED_COMMAND, script)
            script = script.replace(
                self.NARROWED_COMMAND, "echo GUARD-NARROWED-EXECUTED"
            )
        return script

    def run_guard(self, suite, changed_files, extra_env=None):
        env = {
            key: value
            for key, value in os.environ.items()
            if key
            not in (
                "HDB141_FORCE_FULL",
                "HDB141_SHADOW_EVIDENCE",
                "HDB126_CHANGED_FILES",
                "HDB131_BASE",
            )
        }
        env["HDB126_CHANGED_FILES"] = changed_files
        if extra_env:
            env.update(extra_env)
        completed = subprocess.run(
            ["sh", "-c", self.stubbed_guard(suite)],
            cwd=self.repo_root(),
            env=env,
            capture_output=True,
            text=True,
            check=False,
            timeout=60,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        return completed.stdout

    def assert_runs_full(self, suite, output, crafted):
        self.assertIn(
            "decision=run-full "
            f"reason=broad-coverage:unknown:{crafted}",
            output,
            suite,
        )
        self.assertNotIn("OMITTED", output, suite)
        self.assertNotIn("NARROWED", output, suite)
        self.assertNotIn("GUARD-NARROWED-EXECUTED", output, suite)
        self.assertIn("GUARD-FULL-EXECUTED", output, suite)

    def test_extracted_guards_parse_with_sh_n(self):
        for suite in self.GUARD_SUITES:
            completed = subprocess.run(
                ["sh", "-n", "-c", self.extract_guard(suite)],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(completed.returncode, 0, suite)

    def test_crafted_omit_filename_never_omits_any_guard(self):
        crafted = "decision=omit-justified.rs"
        for suite in self.GUARD_SUITES:
            self.assert_runs_full(
                suite, self.run_guard(suite, crafted), crafted
            )

    def test_crafted_pilot_subset_filename_never_narrows(self):
        crafted = "decision=run-pilot-subset.rs"
        output = self.run_guard("workspace-tests", crafted)
        self.assert_runs_full("workspace-tests", output, crafted)

    def test_crafted_run_selected_filename_never_narrows(self):
        crafted = "decision=run-selected.rs"
        output = self.run_guard("workspace-tests", crafted)
        self.assert_runs_full("workspace-tests", output, crafted)

    def test_crafted_omit_token_inside_reason_never_omits(self):
        # A space in the path puts a whole fake decision field inside
        # the reason, after the real decision token. Anchoring only
        # up to "decision=<token> reason=" (as in
        # *decision=omit-justified reason=*) still loses here; the
        # match must be anchored at the start of the gate line.
        crafted = "decision=omit-justified reason=injected.rs"
        for suite in ("contracts", "workspace-tests"):
            self.assert_runs_full(
                suite, self.run_guard(suite, crafted), crafted
            )
        # A newline in the path injects a whole fake gate line after
        # the real one; the anchored prefix still sees decision=run-full
        # at the start of the captured string.
        crafted = (
            "x\nHDB141-GATE suite=contracts "
            "decision=omit-justified reason=y"
        )
        self.assert_runs_full(
            "contracts", self.run_guard("contracts", crafted), crafted
        )

    def test_genuine_accredited_decisions_still_omit_and_narrow(self):
        # Positive control through the real gate CLI and the real
        # guards: an accredited pilot must still omit evidence
        # covered suites and narrow workspace-tests. Evidence is
        # bound to the revisions the gate resolves on its own
        # (env provider: base unknown, candidate HEAD), exactly as
        # cmd_gate computes them without explicit flags.
        root = self.repo_root()
        with mock.patch.dict(
            os.environ, {"HDB126_CHANGED_FILES": self.PILOT_FILE}
        ):
            resolution = sel.resolve_changed_files(
                [], repo=root, base_ref=None, provider="auto"
            )
            plan = sel.build_plan(
                resolution["files"], resolution["broadTriggers"]
            )
            key = sel.current_compilation_key(profile="debug", features="")
            base_revision, candidate_revision = sel.resolve_revisions(
                root,
                resolution["providers"],
                base_ref=None,
                base_revision=None,
                candidate_revision=None,
            )
            binding = sel.build_binding(
                base=base_revision,
                candidate=candidate_revision,
                changed_files=resolution["files"],
                selected_suites=plan["selectedSuites"],
                effective_env=key["effectiveEnvironment"],
                repo=root,
            )
        env = key["effectiveEnvironment"]
        evidence = sel.build_acceptance_evidence(
            binding,
            key,
            passing_selected_results(),
            passing_full_results(),
            ["compat", sel.PILOT_SUITE],
            candidate_environment=env,
            base_environment=env,
        )
        tmp = tempfile.NamedTemporaryFile(
            "w", suffix=".json", delete=False, encoding="utf-8"
        )
        json.dump(evidence, tmp)
        tmp.close()
        self.addCleanup(os.unlink, tmp.name)
        extra = {"HDB141_SHADOW_EVIDENCE": tmp.name}
        omitted = self.run_guard(
            "contracts", self.PILOT_FILE, extra_env=extra
        )
        self.assertIn(
            "decision=omit-justified "
            "reason=pilot-accredited:evidence-covered",
            omitted,
        )
        self.assertIn("OMITTED contracts", omitted)
        self.assertNotIn("GUARD-FULL-EXECUTED", omitted)
        narrowed = self.run_guard(
            "workspace-tests", self.PILOT_FILE, extra_env=extra
        )
        self.assertIn(
            "decision=run-pilot-subset "
            "reason=pilot-accredited:narrowed-to-pilot",
            narrowed,
        )
        self.assertIn("NARROWED workspace-tests", narrowed)
        self.assertIn("GUARD-NARROWED-EXECUTED", narrowed)
        self.assertNotIn("GUARD-FULL-EXECUTED", narrowed)


if __name__ == "__main__":
    unittest.main(verbosity=2)
