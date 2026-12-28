#!/usr/bin/env python3
"""New-debt early warning for the local PipelineK runner (HDB-128/HDB-145).

Extends the DT-16 impact selector (``scripts/impact_select.py``) with a
ratchet over *new* debt in the pilot journey only: the CLI edit surface
(``crates/hodei-boards/src/cli.rs`` and ``task_edit_command.rs``) and the
capability catalog (``crates/hodei-boards/src/capabilities.rs``). The
shadow-mode selection contract is untouched: this tool runs beside it
in the ``impact-selection`` stage and never omits a suite.

Layers (HDB-145):

- *Detectors* build a live-code view of each scoped file (comments,
  string contents and ``#[cfg(test)]`` fixtures blanked, offsets and
  line numbers preserved) and extract structural observations from it:
  capability declarations, dispatch literals and expensive-pattern
  counts. Detectors never see the baseline.
- *Evaluation* compares those observations with the measured baseline
  and with compatible execution metrics supplied by the caller.
  ``check`` never runs a suite and never rewrites the baseline: it
  consumes a metrics file produced by an explicit ``measure`` run (or
  by the pipeline) and declares ``no-measurement`` when none is given.
- *Output* renders the classified report (structural blocking,
  measured blocking, advisory warnings, legacy, retired, per-metric
  cost comparison, measurement status).

Semantics (see ``scripts/debt-warn.md`` for the full contract):

- Findings already recorded in ``scripts/debt-baseline.json`` are
  *legacy*: reported, never failing. A neutral change therefore passes
  even though historical debt (a very large ``cli.rs``, a counted
  ``thread::sleep``) is still present.
- A *new* structural finding (announced capability without handler,
  duplicated declaration) fails ``check`` (exit 1) with rule, file,
  subject, detail and a concrete reproduction command.
- Textual counts (expensive patterns, file size) are *contextual
  advisory warnings*, never blocking evidence: a pattern mentioned in
  a comment, a string or a test fixture is not even counted, and a
  real textual increase still only warns. A cost regression blocks
  only as a *measured* regression: baseline and current metrics both
  carry at least three samples and the current median exceeds every
  baseline sample. No arbitrary line limit is invented anywhere:
  every threshold is the measured baseline itself.
- Missing or thin metrics are declared honestly (``no-measurement`` /
  ``insufficient-samples`` / ``missing-samples`` per metric), never
  silently treated as a pass or a regression.
- Retiring a rule requires reason, owner and date, and is refused for
  functional rules (``unhandled-capability``,
  ``duplicate-capability``, ``gate-cost-regression``). Retired
  advisory findings stay visible in the report.

The scan is pure static text analysis over three files: it invokes no
compiler and repeats no compilation. ``measure`` times the fast gate
(this scan plus the pre-existing selector tests) so the added cost is
a number, not an assumption; ``check`` itself runs nothing.

Exit codes: 0 = no new blocking finding, 1 = new blocking findings,
2 = typed configuration/usage error (never a traceback).
"""

from __future__ import annotations

import argparse
import json
import math
import re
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
# in the pilot journey. Counts are baselined per file and computed over
# live code only; growth beyond the measured count is a contextual
# advisory signal, not a measured regression (see gate-cost-regression).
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
        "live code (single-declaration drift).",
    ),
    "gate-cost-regression": Rule(
        "blocking-when-stable", False,
        "Measured fast-gate step median exceeds every baseline "
        "sample, with >=3 samples on both sides.",
    ),
    "textual-cost-signal": Rule(
        "advisory", True,
        "Count of a known-expensive pattern in live code grows "
        "beyond its baselined count in a scoped file. Warning only: "
        "text volume is not measured cost evidence.",
    ),
    "file-growth": Rule(
        "advisory", True,
        "Scoped file grew beyond its baselined line count. Warning "
        "only: size alone is not evidence of debt.",
    ),
    "gate-cost-drift": Rule(
        "advisory", True,
        "Timing moved or could not be compared without stable "
        "evidence (no current metrics, missing samples, or fewer "
        "than 3 samples on a side). Warning only.",
    ),
}


@dataclass
class Finding:
    rule: str
    file: str
    subject: str
    detail: str
    line: int | None = None
    # Evidence kind: "structural" (detector over live code), "textual"
    # (count/size signal) or "measured" (execution metrics). The kind
    # is rendered so a missing handler and a measured regression are
    # never confused.
    kind: str = "structural"
    # Metrics file the reproduction needs, for measured findings.
    metrics_ref: str | None = None

    @property
    def identity(self) -> tuple[str, str, str]:
        return (self.rule, self.file, self.subject)

    def repro(self, root: Path, baseline: Path) -> str:
        command = (
            f"python3 scripts/debt_warn.py check --root {root} "
            f"--baseline {baseline}"
        )
        if self.metrics_ref:
            command += f" --metrics-current {self.metrics_ref}"
        return command


# ---------------------------------------------------------------------------
# Detectors: a live-code view of a Rust source file (pure text work).
#
# Comments, string/char contents and #[cfg(test)] items are blanked to
# spaces without moving any offset, so line numbers still refer to the
# original file. Innocuous mentions (a pattern named in a comment, a
# synthetic declaration inside a test fixture, a dispatch literal in a
# doc comment) therefore never produce - or satisfy - a finding.
# ---------------------------------------------------------------------------

_RAW_PREFIX_RE = re.compile(r"(?:br|r)(#*)\"")
# Token scanner: block-comment openers, line comments, raw/byte/plain
# strings and char literals. Matches are consumed whole, so a "//"
# or a quote inside a string or comment is never read as code.
# The raw alternative comes first so its hash-count group is group 2
# (group 1 is the named raw group itself); the tempered body stops at
# the matching quote-plus-hashes terminator via backreference \2.
# Zero hashes are valid Rust too (r"...", br"..."): (#*) covers them,
# and the empty backreference then terminates at the first quote.
_TOKEN_RE = re.compile(
    r"(?P<raw>(?<![A-Za-z0-9_])(?:br|r)(#*)\"(?:(?!\"\2)[\s\S])*\"\2)"
    r"|(?P<block>/\*)"
    r"|(?P<line>//[^\n]*)"
    r"|(?P<string>(?<![A-Za-z0-9_])b?\"(?:\\.|[^\"\\])*\")"
    r"|(?P<char>'(?:\\.|[^'\\\n])')"
)
_NON_NEWLINE_RE = re.compile(r"[^\n]")
_CFG_TEST_RE = re.compile(r"#\[cfg\s*\(\s*test\s*\)\]")
_ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "0": "\0",
            "\\": "\\", '"': '"', "'": "'"}


def _literal_at(text: str, i: int) -> tuple[int, str] | None:
    """String/byte/raw-string literal starting at i -> (end, value)."""
    if i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_"):
        return None
    raw = _RAW_PREFIX_RE.match(text, i)
    if raw:
        closing = '"' + raw.group(1)
        end = text.find(closing, raw.end())
        if end == -1:
            return (len(text), text[raw.end():])
        return (end + len(closing), text[raw.end():end])
    start = i + 1 if text[i] == "b" and text[i + 1:i + 2] == '"' else i
    if text[start:start + 1] != '"':
        return None
    value: list[str] = []
    j = start + 1
    while j < len(text):
        ch = text[j]
        if ch == "\\" and j + 1 < len(text):
            value.append(_ESCAPES.get(text[j + 1], text[j + 1]))
            j += 2
        elif ch == '"':
            return (j + 1, "".join(value))
        else:
            value.append(ch)
            j += 1
    return (len(text), "".join(value))


def _block_comment_end(text: str, start: int) -> int:
    """End (exclusive) of the nested /* */ comment opening at start."""
    depth = 1
    i = start + 2
    n = len(text)
    while i < n:
        nxt_open = text.find("/*", i)
        nxt_close = text.find("*/", i)
        if nxt_close == -1:
            return n
        if nxt_open != -1 and nxt_open < nxt_close:
            depth += 1
            i = nxt_open + 2
        else:
            depth -= 1
            i = nxt_close + 2
            if depth == 0:
                return i
    return n


def _blank(text: str, *, blank_strings: bool) -> str:
    """Same-length copy with comments (and optionally literals) blanked."""
    out: list[str] = []
    append = out.append
    sub = _NON_NEWLINE_RE.sub
    pos = 0
    skip_until = -1
    for match in _TOKEN_RE.finditer(text):
        start = match.start()
        if start < skip_until:
            continue
        append(text[pos:start])
        kind = match.lastgroup
        if kind == "block":
            end = _block_comment_end(text, start)
            append(sub(" ", text[start:end]))
            pos = skip_until = end
        elif kind == "line" or blank_strings:
            append(sub(" ", match.group(0)))
            pos = match.end()
        else:
            append(match.group(0))
            pos = match.end()
    append(text[pos:])
    return "".join(out)


def mask_strings(text: str) -> str:
    """Blank comments and string/char literal contents (same length)."""
    return _blank(text, blank_strings=True)


def _matching_brace(masked: str, open_index: int) -> int | None:
    depth = 0
    for index in range(open_index, len(masked)):
        if masked[index] == "{":
            depth += 1
        elif masked[index] == "}":
            depth -= 1
            if depth == 0:
                return index
    return None


def _cfg_test_ranges(masked: str) -> list[tuple[int, int]]:
    """Ranges of #[cfg(test)] items in a string-masked text."""
    if "#[cfg" not in masked:
        return []
    ranges: list[tuple[int, int]] = []
    claimed_end = -1
    for match in _CFG_TEST_RE.finditer(masked):
        if match.start() < claimed_end:
            continue
        brace = masked.find("{", match.end())
        semi = masked.find(";", match.end())
        if semi != -1 and (brace == -1 or semi < brace):
            end = semi + 1
        elif brace != -1:
            close = _matching_brace(masked, brace)
            end = (close + 1) if close is not None else len(masked)
        else:
            end = match.end()
        ranges.append((match.start(), end))
        claimed_end = end
    return ranges


def _blank_ranges(text: str, ranges: list[tuple[int, int]]) -> str:
    if not ranges:
        return text
    chars = list(text)
    for start, end in ranges:
        for index in range(start, min(end, len(chars))):
            if chars[index] != "\n":
                chars[index] = " "
    return "".join(chars)


def _literal_value(text: str, match: re.Match[str]) -> str:
    token = match.group(0)
    if match.lastgroup == "raw":
        hashes = _RAW_PREFIX_RE.match(token).group(1)  # type: ignore[union-attr]
        prefix = (2 if token.startswith("br") else 1) + len(hashes) + 1
        return token[prefix:len(token) - len(hashes) - 1]
    inner = token[token.find('"') + 1:-1]
    if "\\" in inner:
        literal = _literal_at(text, match.start())
        return literal[1] if literal is not None else inner
    return inner


def _live_views(
    text: str,
) -> tuple[str, str, list[tuple[int, int, str]]]:
    """One token pass -> (live, masked, literals), cfg(test) blanked.

    *live* keeps string contents, *masked* blanks comments and
    literals; both have identical length to the input and to each
    other. Literals inside #[cfg(test)] ranges are dropped.
    """
    live_parts: list[str] = []
    masked_parts: list[str] = []
    literals: list[tuple[int, int, str]] = []
    sub = _NON_NEWLINE_RE.sub
    pos = 0
    skip_until = -1
    for match in _TOKEN_RE.finditer(text):
        start = match.start()
        if start < skip_until:
            continue
        gap = text[pos:start]
        live_parts.append(gap)
        masked_parts.append(gap)
        kind = match.lastgroup
        if kind == "block":
            end = _block_comment_end(text, start)
            seg = sub(" ", text[start:end])
            live_parts.append(seg)
            masked_parts.append(seg)
            pos = skip_until = end
        elif kind == "line":
            seg = sub(" ", match.group(0))
            live_parts.append(seg)
            masked_parts.append(seg)
            pos = match.end()
        elif kind in ("raw", "string"):
            live_parts.append(match.group(0))
            masked_parts.append(sub(" ", match.group(0)))
            literals.append((start, match.end(), _literal_value(text, match)))
            pos = match.end()
        else:  # char literal
            live_parts.append(match.group(0))
            masked_parts.append(sub(" ", match.group(0)))
            pos = match.end()
    live_parts.append(text[pos:])
    masked_parts.append(text[pos:])
    live = "".join(live_parts)
    masked = "".join(masked_parts)
    ranges = _cfg_test_ranges(masked)
    if ranges:
        live = _blank_ranges(live, ranges)
        masked = _blank_ranges(masked, ranges)
        literals = [
            span for span in literals
            if not any(s <= span[0] < e for s, e in ranges)
        ]
    return live, masked, literals


def live_text(text: str) -> str:
    """Live code view: no comments, no #[cfg(test)] fixtures."""
    return _live_views(text)[0]


def _string_literals(text: str) -> list[tuple[int, int, str]]:
    """(start, end, value) per literal; text must be comment-stripped."""
    literals: list[tuple[int, int, str]] = []
    append = literals.append
    skip_until = -1
    for match in _TOKEN_RE.finditer(text):
        start = match.start()
        if start < skip_until:
            continue
        kind = match.lastgroup
        if kind == "block":
            skip_until = _block_comment_end(text, start)
            continue
        if kind in ("raw", "string"):
            append((start, match.end(), _literal_value(text, match)))
    return literals


def _line_at(text: str, index: int) -> int:
    return text.count("\n", 0, index) + 1


def _first_literal(
    literals: list[tuple[int, int, str]], start: int, end: int
) -> tuple[int, int, str] | None:
    for span in literals:
        if span[0] >= start and span[1] <= end:
            return span
    return None


def _declaration_in_block(
    masked: str,
    literals: list[tuple[int, int, str]],
    open_index: int,
    help_fields: tuple[str, ...],
) -> tuple[int, str, list[str]] | None:
    """(block offset, id, help tokens) for one struct-literal block.

    The id must be a direct field stated as a literal before any
    nested brace; a spread (``..base``) or a computed field is not a
    textual declaration site and is skipped, never misattributed to
    the following block.
    """
    close = _matching_brace(masked, open_index)
    if close is None:
        return None
    body = masked[open_index + 1:close]
    id_match = re.search(r"\bid\s*:", body)
    if id_match is None:
        return None
    if "{" in body[:id_match.start()]:
        return None
    id_start = open_index + 1 + id_match.start()
    id_end = open_index + 1 + id_match.end()
    literal = _first_literal(literals, id_end, close)
    if literal is None or masked[id_end:literal[0]].strip():
        return None
    # The help field may precede id (field order is not assumed):
    # search the whole block, not only from id onward.
    block_start = open_index + 1
    for field_name in help_fields:
        help_match = re.search(
            r"\b" + field_name + r"\s*:\s*&\[", masked[block_start:close]
        )
        if help_match is None:
            continue
        bracket_open = block_start + help_match.end() - 1
        bracket_close = masked.find("]", bracket_open, close)
        if bracket_close == -1:
            continue
        tokens = [value for start, end, value in literals
                  if bracket_open < start and end <= bracket_close]
        if tokens:
            return (id_start, literal[2], tokens)
    return None


def extract_declarations(catalog_text: str) -> list[tuple[str, list[str], int]]:
    """Extract (capability id, cli help path, line) from the catalog.

    Structural over live code only: PilotCapability literals
    (``cli_help:``), Capability literals (nested CliHandle ``help:``)
    and the MCP mapping table (positional ``mcp(...)`` calls).
    Comments and ``#[cfg(test)]`` fixtures contribute nothing.
    """
    return _extract_declarations_live(live_text(catalog_text))


def _extract_declarations_live(
    live: str,
    masked: str | None = None,
    literals: list[tuple[int, int, str]] | None = None,
) -> list[tuple[str, list[str], int]]:
    if masked is None:
        masked = mask_strings(live)
    if literals is None:
        literals = _string_literals(live)
    found: list[tuple[int, str, list[str]]] = []
    for pattern, fields in (
        (r"\bPilotCapability\s*\{", ("cli_help", "help")),
        (r"\bCapability\s*\{", ("help",)),
    ):
        for match in re.finditer(pattern, masked):
            if re.search(r"(?:->|struct)\s*$", masked[:match.start()]):
                continue
            declaration = _declaration_in_block(
                masked, literals, match.end() - 1, fields
            )
            if declaration is not None:
                found.append(declaration)
    # MCP mapping calls are located on the masked text (comments,
    # literal contents and cfg(test) fixtures blanked, exactly like
    # the other detectors) and their arguments are read back from the
    # literal spans: positional (tool, id, command, help array, ...).
    # An mcp(...) spelled inside a string therefore declares nothing.
    for match in re.finditer(r"(?<![A-Za-z0-9_])mcp\s*\(", masked):
        open_paren = match.end() - 1
        depth = 0
        close_paren = None
        for index in range(open_paren, len(masked)):
            if masked[index] == "(":
                depth += 1
            elif masked[index] == ")":
                depth -= 1
                if depth == 0:
                    close_paren = index
                    break
        if close_paren is None:
            continue
        bracket_open = masked.find("&[", match.end(), close_paren)
        if bracket_open == -1:
            continue
        bracket_close = masked.find("]", bracket_open, close_paren)
        if bracket_close == -1:
            continue
        before = [value for start, end, value in literals
                  if match.end() <= start and end <= bracket_open]
        tokens = [value for start, end, value in literals
                  if bracket_open < start and end <= bracket_close]
        if len(before) >= 2 and tokens:
            found.append((match.start(), before[1], tokens))
    found.sort(key=lambda item: item[0])
    return [
        (capability_id, tokens, _line_at(live, offset))
        for offset, capability_id, tokens in found
    ]


def detect_capabilities(
    catalog_live: str,
    cli_live: str,
    catalog_masked: str | None = None,
    cli_literals: set[str] | None = None,
    catalog_literals: list[tuple[int, int, str]] | None = None,
) -> list[Finding]:
    """Structural observations: duplicated ids, probes w/o handler."""
    if cli_literals is None:
        cli_literals = {v for _s, _e, v in _string_literals(cli_live)}
    findings: list[Finding] = []
    seen: dict[str, int] = {}
    declarations = _extract_declarations_live(
        catalog_live, catalog_masked, catalog_literals)
    for capability_id, help_path, line in declarations:
        seen[capability_id] = seen.get(capability_id, 0) + 1
        if seen[capability_id] > 1:
            findings.append(Finding(
                "duplicate-capability", CATALOG_FILE, capability_id,
                f"capability id declared {seen[capability_id]} times",
                line, kind="structural",
            ))
            continue
        missing = [t for t in help_path if t not in cli_literals]
        if missing:
            findings.append(Finding(
                "unhandled-capability", CATALOG_FILE, capability_id,
                f"cli help probe {help_path} has no dispatch literal in "
                f"{CLI_FILE}: missing {missing}",
                line, kind="structural",
            ))
    return findings


def detect_textual_counts(
    raw_texts: dict[str, str],
    live_texts: dict[str, str],
    masked_texts: dict[str, str] | None = None,
) -> dict[str, Any]:
    """Line counts (raw size) + expensive-pattern counts (live code)."""
    counts: dict[str, Any] = {}
    for relative, raw in raw_texts.items():
        masked = (masked_texts[relative] if masked_texts is not None
                  else mask_strings(live_texts[relative]))
        counts[relative] = {
            "lines": raw.count("\n") + (0 if raw.endswith("\n") or not raw else 1),
            "expensive": {p: masked.count(p) for p in EXPENSIVE_PATTERNS},
        }
    return counts


def scan(root: Path) -> tuple[list[Finding], dict[str, Any]]:
    """Detector pass: (structural findings, textual counts) for root."""
    raw_texts: dict[str, str] = {}
    live_texts: dict[str, str] = {}
    masked_texts: dict[str, str] = {}
    literals_by_file: dict[str, list[tuple[int, int, str]]] = {}
    for relative in SCOPED_FILES:
        path = root / relative
        if not path.is_file():
            raise DebtError(f"scoped file missing: {relative} (root={root})")
        raw_texts[relative] = path.read_text(encoding="utf-8")
        live, masked, literals = _live_views(raw_texts[relative])
        live_texts[relative] = live
        masked_texts[relative] = masked
        literals_by_file[relative] = literals
    findings = detect_capabilities(
        live_texts[CATALOG_FILE], live_texts[CLI_FILE],
        masked_texts[CATALOG_FILE],
        cli_literals={v for _s, _e, v in literals_by_file[CLI_FILE]},
        catalog_literals=literals_by_file[CATALOG_FILE],
    )
    counts = detect_textual_counts(raw_texts, live_texts, masked_texts)
    return findings, counts


# ---------------------------------------------------------------------------
# Evaluation: baseline comparison and compatible-metric comparison.
# Nothing here writes to disk, runs a command, or regenerates a baseline.
# ---------------------------------------------------------------------------


def evaluate_counts(
    counts: dict[str, Any], baseline_counts: dict[str, Any]
) -> list[Finding]:
    """Textual observations vs baseline counts: advisory findings only."""
    findings: list[Finding] = []
    for relative, current in counts.items():
        base = baseline_counts.get(relative, {})
        for pattern in EXPENSIVE_PATTERNS:
            now = current["expensive"].get(pattern, 0)
            before = base.get("expensive", {}).get(pattern, 0)
            if now > before:
                findings.append(Finding(
                    "textual-cost-signal", relative, pattern,
                    f"expensive pattern '{pattern}' count {before} -> {now} "
                    f"in live code; textual signal only, not a measured "
                    f"regression (advisory)",
                    kind="textual",
                ))
        base_lines = base.get("lines")
        if base_lines is not None and current["lines"] > base_lines:
            findings.append(Finding(
                "file-growth", relative, relative,
                f"lines {base_lines} -> {current['lines']} "
                f"(+{current['lines'] - base_lines}); advisory only",
                kind="textual",
            ))
    return findings


# Backwards-compatible name for the count evaluator.
count_findings = evaluate_counts


def _samples(value: Any) -> list[float]:
    if isinstance(value, dict):
        value = value.get("samplesS", value.get("samples", []))
    if isinstance(value, list):
        samples: list[float] = []
        for item in value:
            if isinstance(item, bool) or not isinstance(item, (int, float)):
                raise DebtError(
                    f"metric samples must be numbers, got {item!r}"
                )
            samples.append(float(item))
        return samples
    return []


@dataclass
class MetricComparison:
    name: str
    # stable | insufficient-samples | missing-samples |
    # no-measurement | no-baseline
    status: str
    baseline_median: float | None = None
    current_median: float | None = None
    baseline_n: int = 0
    current_n: int = 0


def _median(samples: list[float]) -> float | None:
    # Non-finite samples (NaN/inf from a foreign metrics file) have no
    # usable median; they are reported as no median, never as "nans".
    if not samples or any(not math.isfinite(v) for v in samples):
        return None
    return statistics.median(samples)


def compare_gate_cost(
    baseline_metrics: dict[str, Any],
    current_metrics: dict[str, Any] | None,
    metrics_label: str,
) -> tuple[list[Finding], list[MetricComparison], str]:
    """Compare supplied metrics with baseline metrics.

    Returns (findings, per-metric comparisons, overall measurement
    status). A measured regression blocks only on stable evidence
    (>=3 samples per side and current median above every baseline
    sample); anything thinner is an advisory drift, and absent data
    is declared, never invented.
    """
    findings: list[Finding] = []
    comparisons: list[MetricComparison] = []
    metrics_ref = (
        metrics_label
        if metrics_label and not metrics_label.startswith("(")
        else None
    )
    if current_metrics is None:
        for name, base_value in baseline_metrics.items():
            base_samples = _samples(base_value)
            comparisons.append(MetricComparison(
                name, "no-measurement",
                baseline_median=_median(base_samples),
                baseline_n=len(base_samples),
            ))
        if baseline_metrics:
            findings.append(Finding(
                "gate-cost-drift", metrics_label, "gate-cost",
                "no current metrics supplied; run `debt_warn.py measure` "
                "and pass --metrics-current for a stable comparison "
                "(declared: no measurement)",
                kind="measured", metrics_ref=metrics_ref,
            ))
        return findings, comparisons, "no-measurement"

    for name, base_value in baseline_metrics.items():
        base_samples = _samples(base_value)
        current_samples = _samples(current_metrics.get(name))
        base_median = _median(base_samples)
        now_median = _median(current_samples)
        non_finite = (
            any(not math.isfinite(v) for v in base_samples)
            or any(not math.isfinite(v) for v in current_samples)
        )
        if not base_samples or not current_samples or non_finite:
            comparisons.append(MetricComparison(
                name, "missing-samples", base_median, now_median,
                len(base_samples), len(current_samples),
            ))
            detail = (
                "non-finite samples on one side; advisory until stable "
                "(declared: missing-samples)"
                if non_finite else
                "missing samples on one side; advisory until stable "
                "(declared: missing-samples)"
            )
            findings.append(Finding(
                "gate-cost-drift", metrics_label, name,
                detail,
                kind="measured", metrics_ref=metrics_ref,
            ))
            continue
        stable = (
            len(base_samples) >= MIN_STABLE_SAMPLES
            and len(current_samples) >= MIN_STABLE_SAMPLES
        )
        comparisons.append(MetricComparison(
            name,
            "stable" if stable else "insufficient-samples",
            base_median, now_median,
            len(base_samples), len(current_samples),
        ))
        assert base_median is not None and now_median is not None
        if stable and now_median > max(base_samples):
            findings.append(Finding(
                "gate-cost-regression", metrics_label, name,
                f"measured median {base_median:.3f}s -> {now_median:.3f}s "
                f"exceeds every baseline sample (max "
                f"{max(base_samples):.3f}s, n={len(base_samples)} vs "
                f"n={len(current_samples)})",
                kind="measured", metrics_ref=metrics_ref,
            ))
        elif now_median > base_median:
            findings.append(Finding(
                "gate-cost-drift", metrics_label, name,
                f"measured median {base_median:.3f}s -> {now_median:.3f}s "
                f"without stable evidence (samples {len(base_samples)} "
                f"vs {len(current_samples)}); advisory only",
                kind="measured", metrics_ref=metrics_ref,
            ))
    for name in current_metrics:
        if name not in baseline_metrics:
            current_samples = _samples(current_metrics.get(name))
            comparisons.append(MetricComparison(
                name, "no-baseline",
                current_median=_median(current_samples),
                current_n=len(current_samples),
            ))
    if not baseline_metrics:
        measurement = "no-measurement"
    elif all(c.status == "stable" for c in comparisons
             if c.status != "no-baseline") and comparisons:
        measurement = "measured"
    else:
        measurement = "insufficient-samples"
    return findings, comparisons, measurement


def gate_cost_findings(
    baseline_metrics: dict[str, Any],
    current_metrics: dict[str, Any] | None,
    metrics_label: str,
) -> list[Finding]:
    findings, _comparisons, _measurement = compare_gate_cost(
        baseline_metrics, current_metrics, metrics_label
    )
    return findings


@dataclass
class Report:
    new_blocking: list[Finding] = field(default_factory=list)
    legacy: list[Finding] = field(default_factory=list)
    warnings: list[Finding] = field(default_factory=list)
    retired: list[Finding] = field(default_factory=list)
    comparisons: list[MetricComparison] = field(default_factory=list)
    # measured | insufficient-samples | no-measurement
    measurement: str = "no-measurement"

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
    """Classify detector observations against the baseline.

    Pure with respect to the tree and the baseline file: reads the
    scoped files, runs no command, writes nothing.
    """
    retired_rules = validate_retired(baseline)
    legacy_ids = {
        (entry.get("rule", ""), entry.get("file", ""), entry.get("subject", ""))
        for entry in baseline.get("findings", [])
    }
    findings, counts = scan(root)
    findings += evaluate_counts(counts, baseline.get("counts", {}))
    cost_findings, comparisons, measurement = compare_gate_cost(
        baseline.get("metrics", {}), current_metrics, metrics_label
    )
    findings += cost_findings

    report = Report(comparisons=comparisons, measurement=measurement)
    for finding in findings:
        rule = RULES[finding.rule]
        if finding.rule in retired_rules:
            report.retired.append(finding)
        elif finding.identity in legacy_ids:
            report.legacy.append(finding)
        elif rule.tier in ("blocking", "blocking-when-stable"):
            # gate-cost-regression findings only exist on stable
            # measured evidence (see compare_gate_cost); plain blocking
            # rules block as soon as they are new.
            report.new_blocking.append(finding)
        else:
            report.warnings.append(finding)
    return report


# ---------------------------------------------------------------------------
# Output: rendering only. No detection or evaluation happens here.
# ---------------------------------------------------------------------------


def _fmt_median(value: float | None) -> str:
    return f"{value:.3f}s" if value is not None else "none"


def format_comparison(comparison: MetricComparison) -> str:
    return (
        f"name={comparison.name} status={comparison.status} "
        f"baselineMedian={_fmt_median(comparison.baseline_median)} "
        f"currentMedian={_fmt_median(comparison.current_median)} "
        f"baselineN={comparison.baseline_n} currentN={comparison.current_n}"
    )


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
                f"{label} rule={finding.rule} kind={finding.kind} "
                f"file={finding.file} subject={finding.subject}"
                + (f" line={finding.line}" if finding.line else "")
            )
            lines.append(f"  detail: {finding.detail}")
            lines.append(f"  repro: {finding.repro(root, baseline_path)}")
    lines.append(f"MEASUREMENT {report.measurement}")
    for comparison in report.comparisons:
        lines.append(f"COST {format_comparison(comparison)}")
    lines.append(
        f"VERDICT {report.verdict} newBlocking={len(report.new_blocking)} "
        f"legacy={len(report.legacy)} warnings={len(report.warnings)} "
        f"retired={len(report.retired)}"
    )
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Baseline management and CLI. Baseline regeneration happens only in
# the explicit write-baseline / retire commands, never inside check
# or measure.
# ---------------------------------------------------------------------------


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
    if samples < 1:
        raise DebtError(f"--samples must be >= 1, got {samples}")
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
    # Comparison against the shipped baseline, read-only: measuring
    # never regenerates or rewrites the baseline file.
    try:
        baseline_metrics = load_baseline(DEFAULT_BASELINE).get("metrics", {})
    except DebtError as error:
        print(f"BASELINE no-baseline ({error})")
        return 0
    _findings, comparisons, measurement = compare_gate_cost(
        baseline_metrics, metrics, "(measured now)"
    )
    print(f"MEASUREMENT {measurement}")
    for comparison in comparisons:
        print(f"COST {format_comparison(comparison)}")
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
    check.add_argument("--metrics-current", type=Path, default=None,
                       help="compatible metrics JSON from a previous "
                            "`measure` run; check never runs suites itself")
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




