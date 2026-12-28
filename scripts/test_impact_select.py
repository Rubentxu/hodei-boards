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


if __name__ == "__main__":
    unittest.main(verbosity=2)
