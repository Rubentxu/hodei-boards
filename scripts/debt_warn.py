#!/usr/bin/env python3
"""New-debt early warning for the local PipelineK runner (HDB-128).

Extends the DT-16 impact selector (``scripts/impact_select.py``) with a
ratchet over *new* debt in the pilot journey only: the CLI edit surface
(``crates/hodei-boards/src/cli.rs`` and ``task_edit_command.rs``) and the
capability catalog (``crates/hodei-boards/src/capabilities.rs``). The
shadow-mode selection contract is untouched: this tool runs beside it
in the ``impact-selection`` stage and never omits a suite.

Semantics (see ``scripts/debt-warn.md`` for the full contract):

- Findings already recorded in ``scripts/debt-baseline.json`` are
  *legacy*: reported, never failing. A neutral change therefore passes
  even though historical debt (a very large ``cli.rs``, counted
  expensive patterns) is still present.
- A *new* blocking finding fails ``check`` (exit 1) with rule, file,
  subject, detail and a concrete reproduction command.
- Size growth and noisy timing drift are *advisory warnings* until
  they carry stable evidence: file growth never blocks, and a timing
  regression blocks only when both baseline and current carry at
  least three samples and the current median exceeds every baseline
  sample. No arbitrary line limit is invented anywhere: every
  threshold is the measured baseline itself.
- Retiring a rule requires reason, owner and date, and is refused for
  functional rules (``unhandled-capability``,
  ``duplicate-capability``, ``cost-regression``,
  ``gate-cost-regression``): retiring one of those would hide a
  missing handler or a functional cost regression, so the tool
  refuses instead of letting configuration silence it. Retired
  advisory findings stay visible in the report.

The scan is pure static text analysis over three files: it invokes no
compiler and repeats no compilation. ``measure`` times the fast gate
(this scan plus the pre-existing selector tests) so the added cost is
a number, not an assumption.

Exit codes: 0 = no new blocking finding, 1 = new blocking findings,
2 = typed configuration/usage error (never a traceback).
"""

from __future__ import annotations

import argparse
import json
import statistics
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_BASELINE = Path(__file__).resolve().parent / "debt-baseline.json"

SCOPED_FILES = [
    "crates/hodei-boards/src/cli.rs",
    "crates/hodei-boards/src/task_edit_command.rs",
    "crates/hodei-boards/src/capabilities.rs",
]
CLI_FILE = "crates/hodei-boards/src/cli.rs"
CATALOG_FILE = "crates/hodei-boards/src/capabilities.rs"
EDIT_FILE = "crates/hodei-boards/src/task_edit_command.rs"

# Patterns known to add runtime cost when they appear unconditionally
# in the pilot journey. Counts are baselined per file; only growth
# beyond the measured count is new debt.
EXPENSIVE_PATTERNS = ["thread::sleep", "Command::new(", "process::Command"]

MIN_STABLE_SAMPLES = 3


class DebtError(Exception):
    """Typed configuration error: reported as `ERROR ...`, exit 2."""


@dataclass(frozen=True)
class Rule:
    tier: str  # "blocking" | "blocking-when-stable" | "advisory"
    retirable: bool
    purpose: str


RULES: dict[str, Rule] = {
    "unhandled-capability": Rule(
        "blocking", False,
        "Catalog declares a CLI help probe whose path has no dispatch "
        "literal in cli.rs (announced capability without handler).",
    ),
    "duplicate-capability": Rule(
        "blocking", False,
        "Same capability id declared more than once in the catalog "
        "(single-declaration drift).",
    ),
    "cost-regression": Rule(
        "blocking", False,
        "Count of a known-expensive pattern grows beyond its "
        "baselined count in a scoped file.",
    ),
    "gate-cost-regression": Rule(
        "blocking-when-stable", False,
        "Measured fast-gate step median exceeds every baseline "
        "sample, with >=3 samples on both sides.",
    ),
    "file-growth": Rule(
        "advisory", True,
        "Scoped file grew beyond its baselined line count. Warning "
        "only: size alone is not evidence of debt.",
    ),
    "gate-cost-drift": Rule(
        "advisory", True,
        "Timing moved without stable evidence (missing metrics or "
        "fewer than 3 samples on a side). Warning only.",
    ),
}


@dataclass
class Finding:
    rule: str
    file: str
    subject: str
    detail: str
    line: int | None = None

    @property
    def identity(self) -> tuple[str, str, str]:
        return (self.rule, self.file, self.subject)

    def repro(self, root: Path, baseline: Path) -> str:
        return (
            f"python3 scripts/debt_warn.py check --root {root} "
            f"--baseline {baseline}"
        )


def _line_at(text: str, index: int) -> int:
    return text.count("\n", 0, index) + 1


def extract_declarations(catalog_text: str) -> list[tuple[str, list[str], int]]:
    """Extract (capability id, cli help path, line) from the catalog.

    Covers the three declaration sites: pilot declarations
    (``cli_help:``), CLI-only capabilities (``help:``) and the MCP
    mapping table (positional ``mcp(...)`` calls).
    """
    import re

    declarations: list[tuple[str, list[str], int]] = []
    literal_array = r"&\[([^\]]*)\]"
    for match in re.finditer(r'id:\s*"([^"]+)"', catalog_text):
        window = catalog_text[match.end(): match.end() + 900]
        help_match = re.search(r"cli_help:\s*" + literal_array, window) or \
            re.search(r"(?<![A-Za-z_])help:\s*" + literal_array, window)
        if help_match is None:
            continue
        tokens = re.findall(r'"([^"]+)"', help_match.group(1))
        if tokens:
            declarations.append(
                (match.group(1), tokens, _line_at(catalog_text, match.start()))
            )
    for match in re.finditer(
        r'mcp\(\s*"[^"]+",\s*"([^"]+)",\s*"[^"]+",\s*&\[([^\]]*)\]',
        catalog_text,
        re.S,
    ):
        tokens = re.findall(r'"([^"]+)"', match.group(2))
        if tokens:
            declarations.append(
                (match.group(1), tokens, _line_at(catalog_text, match.start()))
            )
    return declarations


def scan(root: Path) -> tuple[list[Finding], dict[str, Any]]:
    """Static scan returning (findings without baseline context, counts)."""
    import re

    texts: dict[str, str] = {}
    for relative in SCOPED_FILES:
        path = root / relative
        if not path.is_file():
            raise DebtError(f"scoped file missing: {relative} (root={root})")
        texts[relative] = path.read_text(encoding="utf-8")

    findings: list[Finding] = []
    cli_literals = set(re.findall(r'"([^"\n]+)"', texts[CLI_FILE]))

    seen: dict[str, int] = {}
    for capability_id, help_path, line in extract_declarations(texts[CATALOG_FILE]):
        seen[capability_id] = seen.get(capability_id, 0) + 1
        if seen[capability_id] > 1:
            findings.append(Finding(
                "duplicate-capability", CATALOG_FILE, capability_id,
                f"capability id declared {seen[capability_id]} times",
                line,
            ))
            continue
        missing = [t for t in help_path if t not in cli_literals]
        if missing:
            findings.append(Finding(
                "unhandled-capability", CATALOG_FILE, capability_id,
                f"cli help probe {help_path} has no dispatch literal in "
                f"{CLI_FILE}: missing {missing}",
                line,
            ))

    counts: dict[str, Any] = {}
    for relative in SCOPED_FILES:
        text = texts[relative]
        counts[relative] = {
            "lines": text.count("\n") + (0 if text.endswith("\n") or not text else 1),
            "expensive": {p: text.count(p) for p in EXPENSIVE_PATTERNS},
        }
    return findings, counts


def count_findings(counts: dict[str, Any], baseline_counts: dict[str, Any]) -> list[Finding]:
    findings: list[Finding] = []
    for relative, current in counts.items():
        base = baseline_counts.get(relative, {})
        for pattern in EXPENSIVE_PATTERNS:
            now = current["expensive"].get(pattern, 0)
            before = base.get("expensive", {}).get(pattern, 0)
            if now > before:
                findings.append(Finding(
                    "cost-regression", relative, pattern,
                    f"expensive pattern '{pattern}' count {before} -> {now} "
                    f"(baseline is the measured count, not a line limit)",
                ))
        base_lines = base.get("lines")
        if base_lines is not None and current["lines"] > base_lines:
            findings.append(Finding(
                "file-growth", relative, relative,
                f"lines {base_lines} -> {current['lines']} "
                f"(+{current['lines'] - base_lines}); advisory only",
            ))
    return findings


def _samples(value: Any) -> list[float]:
    if isinstance(value, dict):
        value = value.get("samplesS", value.get("samples", []))
    if isinstance(value, list):
        return [float(v) for v in value]
    return []


def gate_cost_findings(
    baseline_metrics: dict[str, Any],
    current_metrics: dict[str, Any] | None,
    metrics_label: str,
) -> list[Finding]:
    findings: list[Finding] = []
    if current_metrics is None:
        if not baseline_metrics:
            return findings
        findings.append(Finding(
            "gate-cost-drift", metrics_label, "gate-cost",
            "no current metrics supplied; run `debt_warn.py measure` "
            "and pass --metrics-current for a stable comparison",
        ))
        return findings
    for name, base_value in baseline_metrics.items():
        base_samples = _samples(base_value)
        current_samples = _samples(current_metrics.get(name))
        if not base_samples or not current_samples:
            findings.append(Finding(
                "gate-cost-drift", metrics_label, name,
                "missing samples on one side; advisory until stable",
            ))
            continue
        base_median = statistics.median(base_samples)
        now_median = statistics.median(current_samples)
        stable = (
            len(base_samples) >= MIN_STABLE_SAMPLES
            and len(current_samples) >= MIN_STABLE_SAMPLES
        )
        if stable and now_median > max(base_samples):
            findings.append(Finding(
                "gate-cost-regression", metrics_label, name,
                f"median {base_median:.3f}s -> {now_median:.3f}s exceeds "
                f"every baseline sample (max {max(base_samples):.3f}s, "
                f"n={len(base_samples)} vs n={len(current_samples)})",
            ))
        elif now_median > base_median:
            findings.append(Finding(
                "gate-cost-drift", metrics_label, name,
                f"median {base_median:.3f}s -> {now_median:.3f}s without "
                f"stable evidence (samples {len(base_samples)} vs "
                f"{len(current_samples)}); advisory only",
            ))
    return findings


@dataclass
class Report:
    new_blocking: list[Finding] = field(default_factory=list)
    legacy: list[Finding] = field(default_factory=list)
    warnings: list[Finding] = field(default_factory=list)
    retired: list[Finding] = field(default_factory=list)

    @property
    def verdict(self) -> str:
        return "FAIL" if self.new_blocking else "PASS"


def load_baseline(path: Path) -> dict[str, Any]:
    if not path.is_file():
        raise DebtError(f"baseline file missing: {path}")
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as error:
        raise DebtError(f"baseline file unreadable: {path}: {error}") from error
    if not isinstance(data, dict):
        raise DebtError(f"baseline file is not a JSON object: {path}")
    return data


def validate_retired(baseline: dict[str, Any]) -> dict[str, dict[str, Any]]:
    retired: dict[str, dict[str, Any]] = {}
    for entry in baseline.get("retiredRules", []):
        rule_name = entry.get("rule", "")
        rule = RULES.get(rule_name)
        if rule is None:
            raise DebtError(f"baseline retires unknown rule '{rule_name}'")
        if not rule.retirable:
            raise DebtError(
                f"baseline retires functional rule '{rule_name}': refused. "
                "Retiring it would hide functional failures; see "
                "scripts/debt-warn.md (rule retirement)."
            )
        retired[rule_name] = entry
    return retired


def evaluate(
    root: Path,
    baseline: dict[str, Any],
    current_metrics: dict[str, Any] | None = None,
    metrics_label: str = "(current metrics)",
) -> Report:
    retired_rules = validate_retired(baseline)
    legacy_ids = {
        (entry.get("rule", ""), entry.get("file", ""), entry.get("subject", ""))
        for entry in baseline.get("findings", [])
    }
    findings, counts = scan(root)
    findings += count_findings(counts, baseline.get("counts", {}))
    findings += gate_cost_findings(
        baseline.get("metrics", {}), current_metrics, metrics_label
    )

    report = Report()
    for finding in findings:
        rule = RULES[finding.rule]
        if finding.rule in retired_rules:
            report.retired.append(finding)
        elif finding.identity in legacy_ids:
            report.legacy.append(finding)
        elif rule.tier in ("blocking", "blocking-when-stable"):
            # gate-cost-regression findings only exist on stable
            # evidence (see gate_cost_findings); plain blocking rules
            # block as soon as they are new.
            report.new_blocking.append(finding)
        else:
            report.warnings.append(finding)
    return report


def render(report: Report, root: Path, baseline_path: Path) -> str:
    lines = [f"DEBT-WARN root={root} baseline={baseline_path}"]
    for label, bucket in (
        ("NEW-BLOCKING", report.new_blocking),
        ("LEGACY grandfathered", report.legacy),
        ("WARN advisory", report.warnings),
        ("RETIRED visible", report.retired),
    ):
        for finding in bucket:
            lines.append(
                f"{label} rule={finding.rule} file={finding.file} "
                f"subject={finding.subject}"
                + (f" line={finding.line}" if finding.line else "")
            )
            lines.append(f"  detail: {finding.detail}")
            lines.append(f"  repro: {finding.repro(root, baseline_path)}")
    lines.append(
        f"VERDICT {report.verdict} newBlocking={len(report.new_blocking)} "
        f"legacy={len(report.legacy)} warnings={len(report.warnings)} "
        f"retired={len(report.retired)}"
    )
    return "\n".join(lines)


def retire_rule(
    baseline_path: Path, rule_name: str, reason: str, owner: str, date: str
) -> None:
    """Record a rule retirement in the baseline, or refuse typed."""
    rule = RULES.get(rule_name)
    if rule is None:
        raise DebtError(
            f"unknown rule '{rule_name}'; known rules: {sorted(RULES)}"
        )
    if not rule.retirable:
        raise DebtError(
            f"rule '{rule_name}' is functional and cannot be retired: "
            "retiring it would hide functional failures (a missing "
            "handler or a functional cost regression). Fix the "
            "evidence requirements in code instead; see "
            "scripts/debt-warn.md (rule retirement)."
        )
    for label, value in (("reason", reason), ("owner", owner), ("date", date)):
        if not value or not value.strip():
            raise DebtError(f"retirement requires a non-empty {label}")
    baseline = load_baseline(baseline_path)
    entries = baseline.setdefault("retiredRules", [])
    entries[:] = [e for e in entries if e.get("rule") != rule_name]
    entries.append(
        {"rule": rule_name, "reason": reason.strip(),
         "owner": owner.strip(), "date": date.strip()}
    )
    baseline_path.write_text(
        json.dumps(baseline, indent=2) + "\n", encoding="utf-8"
    )


def build_baseline(root: Path, metrics: dict[str, Any] | None) -> dict[str, Any]:
    findings, counts = scan(root)
    return {
        "task": "HDB-128",
        "note": (
            "Legacy findings recorded here are grandfathered (reported, "
            "non-failing). Counts are measured from the tree, never "
            "invented limits. See scripts/debt-warn.md."
        ),
        "findings": [
            {"rule": f.rule, "file": f.file, "subject": f.subject,
             "detail": f.detail}
            for f in findings
        ],
        "counts": counts,
        "metrics": metrics or {},
        "retiredRules": [],
    }


def _timed(command: list[str], samples: int) -> list[float]:
    results: list[float] = []
    for _ in range(samples):
        start = time.perf_counter()
        subprocess.run(command, capture_output=True, text=True,
                       timeout=600, check=False)
        results.append(time.perf_counter() - start)
    return results


def measure_metrics(root: Path, samples: int) -> dict[str, Any]:
    script_dir = Path(__file__).resolve().parent
    steps = {
        "debt-scan": [sys.executable, str(script_dir / "debt_warn.py"),
                      "check", "--root", str(root),
                      "--baseline", str(DEFAULT_BASELINE)],
        "selector-tests": [sys.executable,
                            str(script_dir / "test_impact_select.py")],
    }
    metrics: dict[str, Any] = {}
    for name, command in steps.items():
        values = _timed(command, samples)
        metrics[name] = {"samplesS": [round(v, 3) for v in values],
                         "medianS": round(statistics.median(values), 3)}
    return metrics


def _load_metrics(path: Path) -> dict[str, Any]:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise DebtError(f"metrics file unreadable: {path}: {error}") from error
    if not isinstance(data, dict):
        raise DebtError(f"metrics file is not a JSON object: {path}")
    return data


def cmd_check(args: argparse.Namespace) -> int:
    baseline = load_baseline(args.baseline)
    current = _load_metrics(args.metrics_current) if args.metrics_current else None
    label = str(args.metrics_current) if args.metrics_current else "(no current metrics)"
    report = evaluate(args.root, baseline, current, label)
    print(render(report, args.root, args.baseline))
    return 1 if report.new_blocking else 0


def cmd_measure(args: argparse.Namespace) -> int:
    metrics = measure_metrics(args.root, args.samples)
    payload = json.dumps(metrics, indent=2)
    if args.out:
        args.out.write_text(payload + "\n", encoding="utf-8")
    scan_median = metrics["debt-scan"]["medianS"]
    print(f"MEASURE samples={args.samples} (no compilation invoked)")
    for name, entry in metrics.items():
        print(f"  {name}: median={entry['medianS']:.3f}s samples={entry['samplesS']}")
    print(
        f"ADDED-COST debt-scan median={scan_median:.3f}s "
        "(the new fast-gate cost; selector-tests pre-exist since HDB-126)"
    )
    return 0


def cmd_write_baseline(args: argparse.Namespace) -> int:
    metrics = _load_metrics(args.metrics) if args.metrics else None
    baseline = build_baseline(args.root, metrics)
    if args.out.is_file():
        try:
            previous = load_baseline(args.out)
            baseline["retiredRules"] = previous.get("retiredRules", [])
        except DebtError:
            pass
    args.out.write_text(json.dumps(baseline, indent=2) + "\n", encoding="utf-8")
    print(
        f"WROTE-BASELINE {args.out} legacyFindings={len(baseline['findings'])} "
        f"countsFiles={len(baseline['counts'])}"
    )
    return 0


def cmd_retire(args: argparse.Namespace) -> int:
    retire_rule(args.baseline, args.rule, args.reason, args.owner, args.date)
    print(
        f"RETIRED rule={args.rule} owner={args.owner} date={args.date} "
        "findings stay visible as RETIRED in check output"
    )
    return 0


def cmd_rules(args: argparse.Namespace) -> int:
    for name in sorted(RULES):
        rule = RULES[name]
        print(
            f"RULE {name} tier={rule.tier} retirable={rule.retirable} "
            f"purpose=\"{rule.purpose}\""
        )
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    check = sub.add_parser("check", help="fail only on new blocking debt")
    check.add_argument("--root", type=Path, default=REPO_ROOT)
    check.add_argument("--baseline", type=Path, default=DEFAULT_BASELINE)
    check.add_argument("--metrics-current", type=Path, default=None)
    check.set_defaults(func=cmd_check)

    measure = sub.add_parser(
        "measure", help="time the fast gate without compiling anything"
    )
    measure.add_argument("--root", type=Path, default=REPO_ROOT)
    measure.add_argument("--samples", type=int, default=3)
    measure.add_argument("--out", type=Path, default=None)
    measure.set_defaults(func=cmd_measure)

    write = sub.add_parser("write-baseline", help="record current debt as legacy")
    write.add_argument("--root", type=Path, default=REPO_ROOT)
    write.add_argument("--out", type=Path, default=DEFAULT_BASELINE)
    write.add_argument("--metrics", type=Path, default=None,
                       help="metrics JSON from `measure` to embed")
    write.set_defaults(func=cmd_write_baseline)

    retire = sub.add_parser(
        "retire", help="retire an advisory rule (functional rules refused)"
    )
    retire.add_argument("rule")
    retire.add_argument("--baseline", type=Path, default=DEFAULT_BASELINE)
    retire.add_argument("--reason", required=True)
    retire.add_argument("--owner", required=True)
    retire.add_argument("--date", required=True,
                        help="retirement date, YYYY-MM-DD")
    retire.set_defaults(func=cmd_retire)

    rules = sub.add_parser("rules", help="print the rule catalog")
    rules.set_defaults(func=cmd_rules)
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        return int(args.func(args))
    except DebtError as error:
        print(f"ERROR {error}")
        return 2


if __name__ == "__main__":
    sys.exit(main())
