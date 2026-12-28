#!/usr/bin/env python3
"""Unit tests for the HDB-128 new-debt warning (scripts/debt_warn.py).

Run with: python3 scripts/test_debt_warn.py

Seeded fixtures are synthetic trees in a temp directory: one announces
a capability without handler, one grows an expensive pattern, one
carries only legacy debt. The shipped baseline and the real catalog
are checked against the real tree as well.
"""

import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import debt_warn as dw

REPO_ROOT = Path(__file__).resolve().parents[1]

GOOD_CATALOG = '''
pub const PILOT_CAPABILITIES: &[PilotCapability] = &[
    PilotCapability {
        id: "task.edit",
        cli_help: &["task", "edit"],
    },
];
'''

SEEDED_CATALOG = GOOD_CATALOG + '''
// Seeded in HDB-128 tests: announced, but cli.rs has no "teleport".
pub const SEEDED: &[PilotCapability] = &[
    PilotCapability {
        id: "task.teleport",
        cli_help: &["task", "teleport"],
    },
];
'''

GOOD_CLI = '''
pub fn run_task(args: &[String]) {
    match args[0].as_str() {
        "list" | "edit" => {}
        _ => {}
    }
    let _ = "task";
}
'''

EDIT_OK = "pub fn edit() {}\n"


def make_tree(testcase, catalog=GOOD_CATALOG, cli=GOOD_CLI, edit=EDIT_OK):
    tmp = tempfile.TemporaryDirectory()
    testcase.addCleanup(tmp.cleanup)
    src = Path(tmp.name) / "crates/hodei-boards/src"
    src.mkdir(parents=True)
    (src / "capabilities.rs").write_text(catalog, encoding="utf-8")
    (src / "cli.rs").write_text(cli, encoding="utf-8")
    (src / "task_edit_command.rs").write_text(edit, encoding="utf-8")
    return Path(tmp.name)


def baseline_for(tree, findings=None, retired=None, metrics=None):
    """Baseline whose counts match the tree (neutral by construction)."""
    _, counts = dw.scan(tree)
    return {
        "findings": findings or [],
        "counts": counts,
        "metrics": metrics or {},
        "retiredRules": retired or [],
    }


class NeutralChangeTest(unittest.TestCase):
    def test_neutral_tree_with_no_debt_passes(self):
        tree = make_tree(self)
        report = dw.evaluate(tree, baseline_for(tree))
        self.assertEqual(report.verdict, "PASS")
        self.assertEqual(report.new_blocking, [])
        blocking = [f for f in report.warnings
                    if dw.RULES[f.rule].tier.startswith("blocking")]
        self.assertEqual(blocking, [])

    def test_legacy_unhandled_capability_is_grandfathered(self):
        # Historical debt already in the baseline must not fail a
        # neutral change: the same seeded finding, recorded as
        # legacy, reports as LEGACY and the verdict is PASS.
        tree = make_tree(self, catalog=SEEDED_CATALOG)
        legacy = [{
            "rule": "unhandled-capability",
            "file": dw.CATALOG_FILE,
            "subject": "task.teleport",
        }]
        report = dw.evaluate(tree, baseline_for(tree, findings=legacy))
        self.assertEqual(report.verdict, "PASS")
        self.assertEqual(report.new_blocking, [])
        self.assertEqual(len(report.legacy), 1)
        self.assertEqual(report.legacy[0].subject, "task.teleport")


class SeededDetectionTest(unittest.TestCase):
    def test_unhandled_capability_reports_rule_file_and_repro(self):
        tree = make_tree(self, catalog=SEEDED_CATALOG)
        report = dw.evaluate(tree, baseline_for(tree))
        self.assertEqual(report.verdict, "FAIL")
        finding = report.new_blocking[0]
        self.assertEqual(finding.rule, "unhandled-capability")
        self.assertEqual(finding.file, dw.CATALOG_FILE)
        self.assertEqual(finding.subject, "task.teleport")
        self.assertIn("teleport", finding.detail)
        text = dw.render(report, tree, Path("baseline.json"))
        self.assertIn("rule=unhandled-capability", text)
        self.assertIn("file=crates/hodei-boards/src/capabilities.rs", text)
        self.assertIn("repro: python3 scripts/debt_warn.py check", text)

    def test_seeded_cost_regression_blocks(self):
        costly = EDIT_OK + "fn wait() { std::thread::sleep(x); }\n"
        tree = make_tree(self, edit=costly)
        baseline = baseline_for(make_tree(self))  # counts: sleep = 0
        report = dw.evaluate(tree, baseline)
        self.assertEqual(report.verdict, "FAIL")
        subjects = {(f.rule, f.subject) for f in report.new_blocking}
        self.assertIn(("cost-regression", "thread::sleep"), subjects)

    def test_baselined_expensive_pattern_does_not_block(self):
        # cli.rs already carries one baselined sleep in the real tree;
        # growth is judged against the count, not against zero.
        tree = make_tree(self, edit=EDIT_OK + "fn wait() { std::thread::sleep(x); }\n")
        baseline = baseline_for(tree)
        report = dw.evaluate(tree, baseline)
        self.assertEqual(report.new_blocking, [])

    def test_duplicate_capability_blocks(self):
        catalog = GOOD_CATALOG + "\n" + \
            'const DUP: &[PilotCapability] = &[PilotCapability { id: "task.edit", cli_help: &["task", "edit"], }];\n'
        tree = make_tree(self, catalog=catalog)
        report = dw.evaluate(tree, baseline_for(tree))
        rules = [f.rule for f in report.new_blocking]
        self.assertIn("duplicate-capability", rules)


class AdvisoryTest(unittest.TestCase):
    def test_file_growth_is_warning_only(self):
        tree = make_tree(self, edit=EDIT_OK + "// filler\n" * 500)
        baseline = baseline_for(make_tree(self))
        report = dw.evaluate(tree, baseline)
        self.assertEqual(report.verdict, "PASS")
        self.assertEqual(report.new_blocking, [])
        self.assertTrue(any(f.rule == "file-growth" for f in report.warnings))

    def test_gate_cost_blocks_only_with_stable_evidence(self):
        tree = make_tree(self)
        baseline = baseline_for(
            tree, metrics={"debt-scan": {"samplesS": [0.10, 0.11, 0.12]}})
        stable_current = {"debt-scan": {"samplesS": [1.10, 1.20, 1.30]}}
        report = dw.evaluate(tree, baseline, stable_current, "metrics.json")
        self.assertEqual(report.verdict, "FAIL")
        self.assertEqual(report.new_blocking[0].rule, "gate-cost-regression")

    def test_gate_cost_without_stable_evidence_warns_only(self):
        tree = make_tree(self)
        baseline = baseline_for(
            tree, metrics={"debt-scan": {"samplesS": [0.10, 0.11, 0.12]}})
        thin_current = {"debt-scan": {"samplesS": [9.99]}}
        report = dw.evaluate(tree, baseline, thin_current, "metrics.json")
        self.assertEqual(report.verdict, "PASS")
        self.assertTrue(any(f.rule == "gate-cost-drift" for f in report.warnings))

    def test_no_metrics_is_advisory_not_failure(self):
        tree = make_tree(self)
        baseline = baseline_for(
            tree, metrics={"debt-scan": {"samplesS": [0.1, 0.2, 0.3]}})
        report = dw.evaluate(tree, baseline)
        self.assertEqual(report.verdict, "PASS")
        self.assertTrue(any(f.rule == "gate-cost-drift" for f in report.warnings))


class RetirementTest(unittest.TestCase):
    def write_baseline(self, baseline):
        tmp = tempfile.NamedTemporaryFile(
            "w", suffix=".json", delete=False, encoding="utf-8")
        json.dump(baseline, tmp)
        tmp.close()
        self.addCleanup(os.unlink, tmp.name)
        return Path(tmp.name)

    def test_advisory_rule_retires_and_stays_visible(self):
        tree = make_tree(self, edit=EDIT_OK + "// filler\n" * 50)
        baseline = baseline_for(make_tree(self))
        path = self.write_baseline(baseline)
        dw.retire_rule(path, "file-growth", "noisy while cli.rs is split",
                       "hodei-boards team", "2026-12-26")
        retired_baseline = dw.load_baseline(path)
        report = dw.evaluate(tree, retired_baseline)
        self.assertEqual(report.verdict, "PASS")
        self.assertEqual(report.warnings, [])
        self.assertTrue(any(f.rule == "file-growth" for f in report.retired))

    def test_functional_rule_retirement_is_refused(self):
        path = self.write_baseline(baseline_for(make_tree(self)))
        for rule in ("unhandled-capability", "duplicate-capability",
                     "cost-regression", "gate-cost-regression"):
            with self.assertRaises(dw.DebtError):
                dw.retire_rule(path, rule, "trying to hide it",
                               "hodei-boards team", "2026-12-26")

    def test_retirement_requires_reason_owner_and_date(self):
        path = self.write_baseline(baseline_for(make_tree(self)))
        with self.assertRaises(dw.DebtError):
            dw.retire_rule(path, "file-growth", "", "hodei-boards team",
                           "2026-12-26")

    def test_baseline_retiring_functional_rule_is_refused_on_check(self):
        tree = make_tree(self)
        baseline = baseline_for(tree, retired=[{
            "rule": "unhandled-capability", "reason": "hide",
            "owner": "someone", "date": "2026-12-26"}])
        with self.assertRaises(dw.DebtError):
            dw.evaluate(tree, baseline)


class TypedErrorTest(unittest.TestCase):
    def test_missing_scoped_file_is_typed_error_not_traceback(self):
        with tempfile.TemporaryDirectory() as tmp:
            code = dw.main(["check", "--root", tmp,
                            "--baseline", str(dw.DEFAULT_BASELINE)])
            self.assertEqual(code, 2)

    def test_missing_baseline_is_typed_error(self):
        tree = make_tree(self)
        code = dw.main(["check", "--root", str(tree),
                        "--baseline", str(tree / "nope.json")])
        self.assertEqual(code, 2)


class RealTreeTest(unittest.TestCase):
    def test_shipped_baseline_accepts_real_tree(self):
        baseline = dw.load_baseline(dw.DEFAULT_BASELINE)
        report = dw.evaluate(REPO_ROOT, baseline)
        self.assertEqual(report.verdict, "PASS", dw.render(
            report, REPO_ROOT, dw.DEFAULT_BASELINE))
        self.assertEqual(report.new_blocking, [])

    def test_real_catalog_has_no_unhandled_capability(self):
        findings, _counts = dw.scan(REPO_ROOT)
        unhandled = [f for f in findings
                     if f.rule == "unhandled-capability"]
        self.assertEqual(unhandled, [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
