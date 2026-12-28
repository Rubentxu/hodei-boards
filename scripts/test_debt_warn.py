#!/usr/bin/env python3
"""Unit tests for the HDB-128/HDB-145 new-debt warning (scripts/debt_warn.py).

Run with: python3 scripts/test_debt_warn.py

Seeded fixtures are synthetic trees in a temp directory: one announces
a capability without handler, one grows an expensive pattern in live
code, one carries only legacy debt. HDB-145 cases pin that comments,
string contents and #[cfg(test)] fixtures are inert, that textual
counts are advisory while measured regressions block, and that
missing metrics are declared as no measurement. The shipped baseline
and the real catalog are checked against the real tree as well.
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
        self.assertIn("kind=structural", text)
        self.assertIn("file=crates/hodei-boards/src/capabilities.rs", text)
        self.assertIn("repro: python3 scripts/debt_warn.py check", text)
        self.assertNotIn("--metrics-current", finding.repro(tree, Path("b.json")))

    def test_seeded_textual_cost_signal_is_advisory_not_blocking(self):
        # HDB-145: a textual count increase in live code is contextual
        # evidence only. Blocking cost evidence is measured metrics
        # (gate-cost-regression), never text volume.
        costly = EDIT_OK + "fn wait() { std::thread::sleep(x); }\n"
        tree = make_tree(self, edit=costly)
        baseline = baseline_for(make_tree(self))  # counts: sleep = 0
        report = dw.evaluate(tree, baseline)
        self.assertEqual(report.verdict, "PASS")
        self.assertEqual(report.new_blocking, [])
        signal = [f for f in report.warnings
                  if f.rule == "textual-cost-signal"]
        self.assertEqual(len(signal), 1)
        self.assertEqual(signal[0].subject, "thread::sleep")
        self.assertEqual(signal[0].kind, "textual")
        self.assertIn("not a measured regression", signal[0].detail)

    def test_baselined_expensive_pattern_does_not_block(self):
        # cli.rs already carries one baselined sleep in the real tree;
        # growth is judged against the count, not against zero.
        tree = make_tree(self, edit=EDIT_OK + "fn wait() { std::thread::sleep(x); }\n")
        baseline = baseline_for(tree)
        report = dw.evaluate(tree, baseline)
        self.assertEqual(report.new_blocking, [])
        self.assertEqual(
            [f for f in report.warnings if f.rule == "textual-cost-signal"],
            [],
        )

    def test_cli_help_before_id_still_blocks(self):
        # Reviewer probe B3: field order is not assumed; a probe
        # stated before id is still this declaration's probe.
        catalog = GOOD_CATALOG + "\n" + (
            'const REV: &[PilotCapability] = &[PilotCapability '
            '{ cli_help: &["task", "revprobe"], id: "task.rev" }];\n'
        )
        tree = make_tree(self, catalog=catalog)
        report = dw.evaluate(tree, baseline_for(tree))
        self.assertEqual(report.verdict, "FAIL")
        self.assertEqual(
            [(f.rule, f.subject) for f in report.new_blocking],
            [("unhandled-capability", "task.rev")],
        )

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
                     "gate-cost-regression"):
            with self.assertRaises(dw.DebtError):
                dw.retire_rule(path, rule, "trying to hide it",
                               "hodei-boards team", "2026-12-26")

    def test_textual_cost_signal_rule_retires(self):
        # The textual signal is advisory noise by design (HDB-145),
        # so retiring it is allowed; the finding stays visible.
        tree = make_tree(self, edit=EDIT_OK + "fn wait() { std::thread::sleep(x); }\n")
        path = self.write_baseline(baseline_for(make_tree(self)))
        dw.retire_rule(path, "textual-cost-signal", "noise while seeded",
                       "hodei-boards team", "2026-12-26")
        report = dw.evaluate(tree, dw.load_baseline(path))
        self.assertEqual(report.verdict, "PASS")
        self.assertTrue(any(f.rule == "textual-cost-signal"
                            for f in report.retired))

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


class InertTextTest(unittest.TestCase):
    """HDB-145 AC#1: comments and fixtures are innocuous, never blocking."""

    def test_commented_expensive_pattern_is_not_counted(self):
        tree = make_tree(self, edit=EDIT_OK + "// never std::thread::sleep(x)\n")
        report = dw.evaluate(tree, baseline_for(make_tree(self)))
        self.assertEqual(report.verdict, "PASS")
        self.assertEqual(
            [f for f in report.warnings if f.rule == "textual-cost-signal"],
            [],
        )

    def test_string_expensive_pattern_is_not_counted(self):
        tree = make_tree(self, edit=EDIT_OK + 'fn f() { let _ = "thread::sleep"; }\n')
        report = dw.evaluate(tree, baseline_for(make_tree(self)))
        self.assertEqual(report.verdict, "PASS")
        self.assertEqual(
            [f for f in report.warnings if f.rule == "textual-cost-signal"],
            [],
        )

    def test_commented_out_declaration_is_not_a_capability(self):
        catalog = GOOD_CATALOG + (
            '// PilotCapability { id: "task.ghost", '
            'cli_help: &["task", "ghost"] }\n'
            '/* PilotCapability { id: "task.blockghost", '
            'cli_help: &["task", "blockghost"] } */\n'
        )
        tree = make_tree(self, catalog=catalog)
        report = dw.evaluate(tree, baseline_for(tree))
        self.assertEqual(report.verdict, "PASS", dw.render(
            report, tree, Path("baseline.json")))
        self.assertEqual(report.new_blocking, [])

    def test_cfg_test_fixture_declarations_and_patterns_are_inert(self):
        # Mirrors the real-tree failure that motivated HDB-145: a
        # synthetic colliding capability built inside #[cfg(test)].
        catalog = GOOD_CATALOG + '''
#[cfg(test)]
mod tests {
    #[test]
    fn fixture() {
        let ghost = PilotCapability { id: "task.ghost", cli_help: &["task", "ghost"] };
        let dupe = PilotCapability { id: "task.edit", cli_help: &["task", "edit"] };
        let _ = (ghost, dupe);
    }
}
'''
        edit = EDIT_OK + '''
#[cfg(test)]
mod tests {
    fn wait() { std::thread::sleep(x); }
}
'''
        tree = make_tree(self, catalog=catalog, edit=edit)
        baseline = baseline_for(make_tree(self))
        report = dw.evaluate(tree, baseline)
        self.assertEqual(report.verdict, "PASS", dw.render(
            report, tree, Path("baseline.json")))
        self.assertEqual(report.new_blocking, [])
        self.assertEqual(
            [f for f in report.warnings if f.rule == "textual-cost-signal"],
            [],
        )

    def test_raw_string_contents_are_inert(self):
        # A pattern or declaration inside a raw string is data, not
        # code; the // inside it must not blank what follows either.
        edit = EDIT_OK + 'fn f() { let _ = r#"thread::sleep // x"#; }\n'
        catalog = GOOD_CATALOG + (
            'const DOC: &str = r#"PilotCapability { id: "task.ghost", '
            'cli_help: &["task", "ghost"] }"#;\n'
        )
        tree = make_tree(self, catalog=catalog, edit=edit)
        report = dw.evaluate(tree, baseline_for(make_tree(self)))
        self.assertEqual(report.verdict, "PASS", dw.render(
            report, tree, Path("baseline.json")))
        self.assertEqual(report.new_blocking, [])
        self.assertEqual(
            [f for f in report.warnings if f.rule == "textual-cost-signal"],
            [],
        )

    def test_mcp_call_inside_raw_string_is_not_a_declaration(self):
        # Reviewer probe B1: an mcp(...) spelled inside a literal is
        # data, not a mapping-table declaration.
        catalog = GOOD_CATALOG + (
            'const DOCM: &str = r#"mcp("toolx", "task.mcpraw", '
            '"task mcpraw", &["task", "mcpraw"], "")"#;\n'
        )
        tree = make_tree(self, catalog=catalog)
        report = dw.evaluate(tree, baseline_for(tree))
        self.assertEqual(report.verdict, "PASS", dw.render(
            report, tree, Path("baseline.json")))
        self.assertEqual(report.new_blocking, [])

    def test_real_mcp_mapping_without_handler_still_blocks(self):
        catalog = GOOD_CATALOG + (
            'const T: &[McpMapping] = &[mcp("task_teleport", '
            '"task.teleport", "task teleport", &["task", "teleport"], "")];\n'
        )
        tree = make_tree(self, catalog=catalog)
        report = dw.evaluate(tree, baseline_for(tree))
        self.assertEqual(report.verdict, "FAIL")
        self.assertEqual(
            [(f.rule, f.subject) for f in report.new_blocking],
            [("unhandled-capability", "task.teleport")],
        )

    def test_zero_hash_raw_string_keeps_following_code(self):
        # Reviewer probe B2a: r"// x" is a raw string with zero
        # hashes; the // inside it is not a comment, so the sleep
        # after it on the same line is real (advisory) code.
        edit = EDIT_OK + 'fn f() { let _ = r"// x"; std::thread::sleep(y); }\n'
        tree = make_tree(self, edit=edit)
        report = dw.evaluate(tree, baseline_for(make_tree(self)))
        self.assertEqual(report.verdict, "PASS")
        signal = [f for f in report.warnings
                  if f.rule == "textual-cost-signal"]
        self.assertEqual([(f.subject,) for f in signal],
                         [("thread::sleep",)])

    def test_zero_hash_raw_string_keeps_following_literal(self):
        # Reviewer probe B2b: same-line "task" after r"// x" in
        # cli.rs is a real dispatch literal, not comment text.
        cli = 'pub fn run() { let _ = r"// x"; let _ = "task"; let _ = "edit"; }\n'
        tree = make_tree(self, cli=cli)
        report = dw.evaluate(tree, baseline_for(tree))
        self.assertEqual(report.verdict, "PASS", dw.render(
            report, tree, Path("baseline.json")))
        self.assertEqual(report.new_blocking, [])

    def test_handler_literal_only_in_comment_still_blocks(self):
        # The inverse inertness: a comment cannot satisfy a handler.
        cli = GOOD_CLI + '// "teleport" used to be dispatched here\n'
        tree = make_tree(self, catalog=SEEDED_CATALOG, cli=cli)
        report = dw.evaluate(tree, baseline_for(tree))
        self.assertEqual(report.verdict, "FAIL")
        self.assertEqual(report.new_blocking[0].rule,
                         "unhandled-capability")
        self.assertEqual(report.new_blocking[0].kind, "structural")


class MeasurementDeclarationTest(unittest.TestCase):
    """HDB-145 AC#2: absent/thin data is declared, never invented."""

    def test_no_metrics_is_declared_no_measurement(self):
        tree = make_tree(self)
        baseline = baseline_for(
            tree, metrics={"debt-scan": {"samplesS": [0.1, 0.2, 0.3]}})
        report = dw.evaluate(tree, baseline)
        self.assertEqual(report.verdict, "PASS")
        self.assertEqual(report.measurement, "no-measurement")
        text = dw.render(report, tree, Path("baseline.json"))
        self.assertIn("MEASUREMENT no-measurement", text)
        self.assertIn("status=no-measurement", text)
        self.assertIn("baselineMedian=0.200s", text)
        drift = [f for f in report.warnings if f.rule == "gate-cost-drift"]
        self.assertEqual(len(drift), 1)
        self.assertEqual(drift[0].kind, "measured")

    def test_thin_samples_are_declared_insufficient(self):
        tree = make_tree(self)
        baseline = baseline_for(
            tree, metrics={"debt-scan": {"samplesS": [0.10, 0.11, 0.12]}})
        report = dw.evaluate(
            tree, baseline, {"debt-scan": {"samplesS": [9.99]}}, "m.json")
        self.assertEqual(report.verdict, "PASS")
        self.assertEqual(report.measurement, "insufficient-samples")
        text = dw.render(report, tree, Path("baseline.json"))
        self.assertIn("MEASUREMENT insufficient-samples", text)
        self.assertIn("status=insufficient-samples", text)

    def test_missing_samples_on_one_side_are_declared(self):
        tree = make_tree(self)
        baseline = baseline_for(
            tree, metrics={"debt-scan": {"samplesS": [0.10, 0.11, 0.12]}})
        report = dw.evaluate(tree, baseline, {}, "m.json")
        self.assertEqual(report.measurement, "insufficient-samples")
        self.assertEqual(report.comparisons[0].status, "missing-samples")
        self.assertIn("status=missing-samples",
                      dw.render(report, tree, Path("baseline.json")))

    def test_current_only_metric_is_declared_no_baseline(self):
        tree = make_tree(self)
        baseline = baseline_for(tree, metrics={})
        report = dw.evaluate(
            tree, baseline,
            {"future-step": {"samplesS": [0.1, 0.2, 0.3]}}, "m.json")
        self.assertEqual(report.measurement, "no-measurement")
        self.assertEqual(report.comparisons[0].status, "no-baseline")

    def test_non_numeric_samples_are_a_typed_error(self):
        tree = make_tree(self)
        baseline = baseline_for(
            tree, metrics={"debt-scan": {"samplesS": ["soon"]}})
        with self.assertRaises(dw.DebtError):
            dw.evaluate(tree, baseline,
                        {"debt-scan": {"samplesS": [0.1]}}, "m.json")

    def test_non_finite_samples_are_declared_missing_not_measured(self):
        tree = make_tree(self)
        baseline = baseline_for(
            tree, metrics={"debt-scan": {"samplesS": [0.10, 0.11, 0.12]}})
        report = dw.evaluate(
            tree, baseline,
            {"debt-scan": {"samplesS": [float("nan")] * 3}}, "m.json")
        self.assertEqual(report.verdict, "PASS")
        self.assertEqual(report.measurement, "insufficient-samples")
        self.assertEqual(report.comparisons[0].status, "missing-samples")
        self.assertIsNone(report.comparisons[0].current_median)
        text = dw.render(report, tree, Path("baseline.json"))
        self.assertNotIn("nans", text)
        self.assertIn("non-finite samples", text)

        infinite = baseline_for(
            tree, metrics={"debt-scan": {"samplesS": [float("inf")] * 3}})
        report = dw.evaluate(
            tree, infinite,
            {"debt-scan": {"samplesS": [0.10, 0.11, 0.12]}}, "m.json")
        self.assertEqual(report.measurement, "insufficient-samples")
        self.assertEqual(report.comparisons[0].status, "missing-samples")
        self.assertIsNone(report.comparisons[0].baseline_median)

    def test_measure_samples_below_one_is_typed_error(self):
        # Never a traceback: --samples 0 must fail typed (exit 2)
        # instead of dying inside statistics.median.
        with self.assertRaises(dw.DebtError):
            dw.measure_metrics(REPO_ROOT, 0)
        code = dw.main(["measure", "--samples", "0"])
        self.assertEqual(code, 2)
        code = dw.main(["measure", "--samples", "-1"])
        self.assertEqual(code, 2)

    def test_check_never_rewrites_the_baseline(self):
        tree = make_tree(self)
        path = Path(tempfile.mkdtemp()) / "baseline.json"
        path.write_text(json.dumps(baseline_for(tree)), encoding="utf-8")
        before = path.read_bytes()
        code = dw.main(["check", "--root", str(tree),
                        "--baseline", str(path)])
        self.assertEqual(code, 0)
        self.assertEqual(path.read_bytes(), before)


class EvidenceKindTest(unittest.TestCase):
    """HDB-145 AC#1: missing handler vs measured regression, distinct."""

    def test_structural_and_measured_findings_carry_distinct_repro(self):
        structural_tree = make_tree(self, catalog=SEEDED_CATALOG)
        structural = dw.evaluate(
            structural_tree, baseline_for(structural_tree))
        finding = structural.new_blocking[0]
        self.assertEqual(finding.kind, "structural")
        self.assertNotIn("--metrics-current",
                         finding.repro(structural_tree, Path("b.json")))

        tree = make_tree(self)
        baseline = baseline_for(
            tree, metrics={"debt-scan": {"samplesS": [0.10, 0.11, 0.12]}})
        measured = dw.evaluate(
            tree, baseline,
            {"debt-scan": {"samplesS": [1.10, 1.20, 1.30]}}, "metrics.json")
        self.assertEqual(measured.verdict, "FAIL")
        self.assertEqual(measured.measurement, "measured")
        regression = measured.new_blocking[0]
        self.assertEqual(regression.rule, "gate-cost-regression")
        self.assertEqual(regression.kind, "measured")
        self.assertIn("--metrics-current metrics.json",
                      regression.repro(tree, Path("b.json")))
        text = dw.render(measured, tree, Path("b.json"))
        self.assertIn("name=debt-scan status=stable", text)
        self.assertIn("baselineMedian=0.110s", text)
        self.assertIn("currentMedian=1.200s", text)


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

    def test_real_counts_are_live_code_counts(self):
        # The one baselined sleep in cli.rs is live code (bounded
        # retry), so the live-code count matches the shipped baseline.
        _findings, counts = dw.scan(REPO_ROOT)
        self.assertEqual(
            counts[dw.CLI_FILE]["expensive"]["thread::sleep"], 1)
        self.assertEqual(
            counts[dw.CATALOG_FILE]["expensive"]["Command::new("], 0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
