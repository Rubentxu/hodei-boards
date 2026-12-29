#!/usr/bin/env python3
"""Impact-based gate selection for the local PipelineK runner (HDB-126).

The runner of record is ``pipeline.kts`` at the repository root: seven
fixed stages (compat, contracts, workspace-tests, release-build,
binary-identity, ops-chart, ops-image) that always run everything.
This tool adds the missing selection layer *around* that runner:

- ``plan`` explains, per suite, why it is selected or skipped for a set
  of changed files. Unknown changes, shared-contract changes and
  active-configuration changes always widen to broad coverage (every
  pipeline stage): the selector fails safe towards *more* tests, never
  fewer. Only files with an explicit narrow mapping (today: the CLI
  edit pilot journey, single test files, ``compat/``, ``deploy/`` and
  documentation) may narrow the selection.
- ``check-cache`` assesses whether reusing an existing compilation
  (the Cargo target directory) is compatible with the current
  configuration. The cache key has four axes -- toolchain, profile,
  features and lockfile digest -- and a mismatch on any axis rejects
  reuse; the caller must then rebuild cold instead of silently
  reusing artifacts built under another configuration.
- ``shadow-compare`` compares the conclusions of the impact-selected
  suites against the full suite. It is the gate that authorizes
  omission: ``plan --enforce`` refuses to skip any suite unless a
  shadow evidence file with verdict PASS is presented. The default
  pipeline mode is shadow (advisory): every stage still runs, so
  nothing is ever omitted without that proof.
- Compilation reuse and acceptance evidence are separate contracts
  (HDB-129). The compilation key says whether artifacts built under
  an identical toolchain, profile, features, lockfile and effective
  environment may be reused. Acceptance evidence additionally binds
  per-suite results (with the command behind each result) to the
  exact base, candidate, change fingerprint, selected suites and
  selector the evidence was produced for. Evidence in the
  pre-HDB-129 format, or bound to another revision, another
  selection or a tree changed after the evidence was produced, is
  refused even when the toolchain is identical, and the plan falls
  back to running everything. A valid evidence covers only suites
  with a positive result: absence, failure or NOT_RUN never count
  as covered. The candidate/base comparison attaches commands and
  results per suite under one shared effective environment and
  lists what was not executed separately. This separation prepares
  selective omission; it does not enable it (shadow stays default).
- Validation result and execution decision are separate local types
  (HDB-140). A ``ValidationResult`` (PASS, FAIL, NOT_RUN or
  INCONCLUSIVE) records only what was observed when suites ran; an
  ``ExecutionDecision`` (omit, execute or widen) records what the
  selector does with that observation. ``decide_execution`` is
  exhaustive over the four results and is consumed by acceptance
  assessment and by the enforce gate; evidence files store results,
  never decisions, so format-2 evidence produced before HDB-140 is
  read and decided exactly as before. The Rust sync vocabulary
  (prepared, applied local, confirmed by receipt) is a different
  concern, shared only as boundary fixture data in
  ``scripts/fixtures/hdb140-boundary.json`` -- never as a dependency
  between the Python and Rust runtimes.

The CLI edit journey (``task_edit_command.rs`` and its tests) is the
pilot: it narrows to the compat oracle (whose create-view-edit
scenario exercises task edit) plus the pilot edit test binaries, each
with a traceable reason. ``cli.rs`` is deliberately not pilot scope
while it remains the CLI aggregator (sync, hooks, worktree, daemon,
...): any change there widens to broad coverage instead of being
misclassified as an edit.

The CLI questions family (``task_questions.rs``, extracted from
``cli.rs`` in HDB-144) is not pilot scope and never inherits the edit
pilot: a change there selects only the questions test binaries
(``task_questions`` and ``decisions_questions``) in the plan, and the
effective gate still runs every pipeline suite in full for this
non-pilot selection, exactly as for any other targeted test file.

This module is pure standard library and never downloads anything.
Changed files come from ``--files``, ``$HDB126_CHANGED_FILES``, or the
git change providers (HDB-131). Three providers are kept separate and
composable:

- ``local``: staged (index) plus pending (worktree) plus untracked
  files of the current worktree.
- ``agent``: commits of the current branch since its merge-base with
  the base ref (default: first existing of ``origin/main``, ``main``,
  ``origin/master``, ``master``, ``origin/develop``, ``develop``;
  override with ``--base``/``$HDB131_BASE``).
- ``pr``: same merge-base mechanism for a pull-request head.

The committed providers always union with ``local``: a clean agent
branch still reports its commits, and uncommitted work on top of them
is never lost. Renames contribute both the original and the final
path; deletions contribute their path. Providers only read local refs
and objects -- never the network. When a committed provider cannot
prove its base (missing base ref, no merge-base, shallow clone) or Git
itself fails, the resolution carries a traceable broad trigger
(``provider-base-missing:…``, ``provider-shallow-clone:…``,
``provider-git-failed:…``) and the plan widens to broad coverage:
never a silent targeted selection from incomplete evidence. When no
source yields files the selector treats the change as unknown and
widens.

Effective consumption (HDB-141): this is the only change that turns
shadow selection into real omission, and only for the accredited
pilot. The ``gate`` subcommand answers, per pipeline suite, whether
the pipeline stage must execute its full command, execute only the
pilot subset, or omit its command because format-2 evidence bound
to this exact change already accredits the suite positively. Any
uncertainty -- evidence absent, rejected or bound to another
revision/selection/tree, a broad plan, a non-pilot target, or a
provider failure already widened into the plan -- returns to full
coverage immediately (``decision=run-full``); the gate never fails
a stage, it widens it. ``$HDB141_FORCE_FULL=1`` (or ``--force-full``)
always forces the full suite. Evidence location: ``--shadow-evidence``,
then ``$HDB141_SHADOW_EVIDENCE``, then
``target/hdb141-evidence.json`` when present. Omitting a covered
suite is not skipping a delivery gate: that exact suite already
passed for this exact change under this exact environment.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
from enum import Enum
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_STORED_KEY = REPO_ROOT / "target" / ".hdb126-cache-key.json"

# HDB-141 effective-consumption knobs, consumed by pipeline.kts guards.
FORCE_FULL_ENV = "HDB141_FORCE_FULL"
SHADOW_EVIDENCE_ENV = "HDB141_SHADOW_EVIDENCE"
DEFAULT_GATE_EVIDENCE = REPO_ROOT / "target" / "hdb141-evidence.json"
FORCE_FULL_VALUES = {"1", "true", "yes"}

# Gate decisions printed as decision=<value> by cmd_gate. The pipeline
# shell guards branch on these exact tokens.
GATE_RUN_FULL = "run-full"
GATE_RUN_SELECTED = "run-selected"
GATE_RUN_PILOT_SUBSET = "run-pilot-subset"
GATE_OMIT_JUSTIFIED = "omit-justified"

# Pipeline stages declared in pipeline.kts, in declaration order.
PIPELINE_SUITES = [
    "compat",
    "contracts",
    "workspace-tests",
    "release-build",
    "binary-identity",
    "ops-chart",
    "ops-image",
]

# Narrow sub-suite inside workspace-tests for the CLI edit pilot.
PILOT_SUITE = "workspace-tests(pilot-edit)"
PILOT_COMMAND = (
    "cargo test --locked --offline -p hodei-boards "
    "--test task_edit_command --test task_content_edit --test cli"
)

SUITE_COMMANDS = {
    "compat": "python3 compat/runner/run_compat.py self-test",
    "contracts": "cargo test --locked --offline --quiet -p hodei-boards-core compat",
    "workspace-tests": "cargo test --locked --offline --workspace",
    PILOT_SUITE: PILOT_COMMAND,
    "release-build": "reuse build-once artifact x86_64-unknown-linux-gnu/release/hodei-boards",
    "binary-identity": "release binary --version and --help",
    "ops-chart": "python3 deploy/helm/validate_chart.py",
    "ops-image": "python3 scripts/oci_image_check.py --binary <build-once> --runner podman",
}

# Categories whose presence always widens the selection to broad.
BROAD_CATEGORIES = {"config", "shared-contract", "unknown"}

# Narrow pilot scope: the edit command module and its test binaries.
# cli.rs stays out while it is the CLI aggregator (sync, hooks,
# worktree, daemon, ...); a change there falls through to unknown
# and widens to broad coverage.
PILOT_FILES = {
    "crates/hodei-boards/src/task_edit_command.rs",
    "crates/hodei-boards/tests/task_edit_command.rs",
    "crates/hodei-boards/tests/task_content_edit.rs",
    "crates/hodei-boards/tests/cli.rs",
}

# CLI questions family (HDB-144): the `task ask` / `task answer`
# module extracted from cli.rs. Deliberately NOT in PILOT_FILES: a
# change here must never be classified as an edit or select the pilot
# suite. The plan selects only the family's own test binaries; the
# HDB-141 effective gate treats this as any other non-pilot targeted
# selection and still runs every pipeline suite in full.
QUESTIONS_FILES = {
    "crates/hodei-boards/src/task_questions.rs",
}

QUESTIONS_TEST_SUITES = [
    "workspace-tests(hodei-boards::task_questions)",
    "workspace-tests(hodei-boards::decisions_questions)",
]

# Crates whose public surface is a shared contract for the composition.
SHARED_CRATE_PREFIXES = (
    "crates/hodei-boards-core/",
    "crates/hodei-boards-fs/",
    "crates/hodei-boards-backlog/",
    "crates/hodei-boards-store/",
)

# Composition files that are contract surface rather than pilot scope.
SHARED_FILES = {
    "crates/hodei-boards/src/lib.rs",
    "crates/hodei-boards/src/capabilities.rs",
    "crates/hodei-boards/build.rs",
}

CONFIG_BASENAMES = {
    "Cargo.lock",
    "Cargo.toml",
    "pipeline.kts",
    "rust-toolchain",
    "rust-toolchain.toml",
    "build.rs",
}

TEST_FILE_RE = re.compile(r"^crates/(?P<crate>[^/]+)/tests/(?P<name>[^/]+)\.rs$")

# Change-provider modes (HDB-131). "auto" unions the agent committed
# provider with the local provider; "pr" unions the PR committed
# provider with local; "agent" names the committed provider for a
# local agent branch; "local" reports only uncommitted work.
PROVIDER_MODES = ("auto", "local", "pr", "agent")

# Candidate base refs for the committed providers, in preference
# order. Only local refs are consulted; nothing is fetched.
DEFAULT_BASE_CANDIDATES = (
    "origin/main",
    "main",
    "origin/master",
    "master",
    "origin/develop",
    "develop",
)

GIT_TIMEOUT_S = 30


def classify(path: str) -> tuple[str, list[str]]:
    """Map one changed path to (category, selected suite names)."""
    normalized = path.replace("\\", "/").lstrip("./")
    basename = normalized.rsplit("/", 1)[-1]
    if (
        basename in CONFIG_BASENAMES
        or normalized.startswith(".cargo/")
        or "/.cargo/" in normalized
    ):
        return "config", list(PIPELINE_SUITES)
    if (
        normalized.startswith(SHARED_CRATE_PREFIXES)
        or normalized in SHARED_FILES
        or normalized.startswith("crates/hodei-boards/proto/")
        or TEST_FILE_RE.match(normalized) is None
        and normalized.endswith("/src/lib.rs")
    ):
        return "shared-contract", list(PIPELINE_SUITES)
    if normalized in PILOT_FILES:
        return "pilot-edit", ["compat", PILOT_SUITE]
    if normalized in QUESTIONS_FILES:
        return "questions-family", list(QUESTIONS_TEST_SUITES)
    match = TEST_FILE_RE.match(normalized)
    if match:
        suite = f"workspace-tests({match.group('crate')}::{match.group('name')})"
        return "test-file", [suite]
    if normalized.startswith("compat/"):
        return "compat-path", ["compat", "contracts"]
    if normalized.startswith(("deploy/", "packaging/")):
        return "ops-path", ["ops-chart", "ops-image"]
    if normalized.endswith(".md"):
        return "docs", ["compat"]
    return "unknown", list(PIPELINE_SUITES)


def build_plan(
    changed_files: list[str],
    extra_broad_triggers: list[str] | None = None,
) -> dict[str, Any]:
    """Build the selection plan with one reason per suite decision.

    ``extra_broad_triggers`` carries provider-level failure motives
    (HDB-131): a missing/unprovable merge-base or a Git failure widens
    to broad even when some files were recovered from other providers.
    """
    reasons: dict[str, list[str]] = {}
    categories: dict[str, str] = {}
    broad_triggers: list[str] = list(extra_broad_triggers or [])
    for path in changed_files:
        category, suites = classify(path)
        categories[path] = category
        if category in BROAD_CATEGORIES:
            broad_triggers.append(f"{category}:{path}")
        for suite in suites:
            reasons.setdefault(suite, []).append(f"{category}:{path}")
    if not changed_files:
        broad_triggers.append("unknown:no-changed-files-detected")
    broad = bool(broad_triggers)
    selected: list[str] = []
    if broad:
        selected = list(PIPELINE_SUITES)
        for suite in selected:
            reasons.setdefault(suite, []).extend(
                f"broad-coverage:{trigger}" for trigger in broad_triggers
            )
    else:
        selected = sorted(reasons.keys(), key=lambda s: list(SUITE_COMMANDS).index(s)
                          if s in SUITE_COMMANDS else len(SUITE_COMMANDS))
    decisions = []
    for suite in PIPELINE_SUITES:
        if broad:
            is_selected = True
        elif suite == "workspace-tests" and PILOT_SUITE in selected:
            is_selected = False
        else:
            is_selected = suite in selected
        suite_reasons = list(reasons.get(suite, []))
        if suite == "workspace-tests" and PILOT_SUITE in selected and not broad:
            suite_reasons.append(
                f"narrowed-to-pilot:{reasons[PILOT_SUITE][0]}"
            )
        if not is_selected and not suite_reasons:
            suite_reasons.append(
                "not-selected:no-changed-file-maps-to-this-suite"
            )
        decisions.append(
            {
                "suite": suite,
                "selected": is_selected,
                "command": SUITE_COMMANDS[suite],
                "reasons": suite_reasons,
            }
        )
    extra_suites = [s for s in selected if s not in PIPELINE_SUITES]
    for suite in extra_suites:
        crate_name = suite.split("(", 1)[1].rstrip(")")
        decisions.append(
            {
                "suite": suite,
                "selected": True,
                "command": (
                    PILOT_COMMAND
                    if suite == PILOT_SUITE
                    else f"cargo test --locked --offline -p {crate_name.split('::')[0]} "
                    f"--test {crate_name.split('::')[1]}"
                ),
                "reasons": list(reasons.get(suite, [])),
            }
        )
    return {
        "mode": "broad" if broad else "targeted",
        "broadTriggers": broad_triggers,
        "changedFiles": changed_files,
        "categories": categories,
        "decisions": decisions,
        "selectedSuites": [d["suite"] for d in decisions if d["selected"]],
    }


CACHE_AXES = ("toolchain", "profile", "features", "lockfile")

# HDB-129: compilation reuse and acceptance are separate contracts.
# COMPILATION_AXES extends the configuration cache axes with the
# effective-environment fingerprint. BINDING_AXES identify the exact
# revision/selection a piece of acceptance evidence was produced
# for; any mismatch refuses the evidence even when COMPILATION_AXES
# match (identical toolchain is never sufficient on its own).
COMPILATION_AXES = CACHE_AXES + ("environmentFingerprint",)
BINDING_AXES = (
    "base",
    "candidate",
    "changeFingerprint",
    "selectedSuites",
    "selector",
    "selectorFingerprint",
    "environmentFingerprint",
)
SELECTOR_ID = "impact-select-v2"
EVIDENCE_FORMAT = 2

# Environment variables that can change compilation or test
# conclusions without changing any tracked file. They are part of
# the effective environment both contracts fingerprint.
EFFECTIVE_ENV_VARS = (
    "CARGO_TARGET_DIR",
    "CARGO_BUILD_TARGET",
    "RUSTFLAGS",
    "RUSTDOCFLAGS",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
)

POSITIVE_RESULTS = {"pass", "passed", "ok", "success"}
NOT_RUN_RESULTS = {"not_run", "not-run", "notrun", "skipped", "skip"}
FAIL_RESULTS = {"fail", "failed", "error"}


class ValidationResult(Enum):
    """What was observed when a suite (or evidence verdict) ran (HDB-140).

    Observation only: a result never carries an execution decision,
    and an inconclusive observation (absent, unknown or unrecognized
    input) is never read as PASS. Values are the stable serialized
    form; inputs are matched case-insensitively through the same
    alias sets :func:`classify_result` uses for its legacy row
    classes ("pass"/"fail"/"not-run"/"unknown"/"absent").
    """

    PASS = "PASS"
    FAIL = "FAIL"
    NOT_RUN = "NOT_RUN"
    INCONCLUSIVE = "INCONCLUSIVE"

    @classmethod
    def from_raw(cls, value: Any) -> "ValidationResult":
        """Classify a raw result, verdict or legacy class string."""
        if value is None:
            return cls.INCONCLUSIVE
        normalized = str(value).strip().lower()
        if normalized in POSITIVE_RESULTS:
            return cls.PASS
        if normalized in NOT_RUN_RESULTS:
            return cls.NOT_RUN
        if normalized in FAIL_RESULTS:
            return cls.FAIL
        return cls.INCONCLUSIVE

    @classmethod
    def from_verdict(cls, value: Any) -> "ValidationResult":
        """Read a stored evidence verdict (exact uppercase tokens).

        Evidence verdicts are produced as exactly ``PASS``/``FAIL``
        (see :func:`compare_candidate_base`); only those tokens --
        plus an explicit ``NOT_RUN`` -- count as observed results.
        Anything else, including alias spellings such as ``pass`` or
        ``ok``, is inconclusive, preserving the pre-HDB-140 gate
        behaviour of refusing every non-``PASS`` verdict.
        """
        return {
            "PASS": cls.PASS,
            "FAIL": cls.FAIL,
            "NOT_RUN": cls.NOT_RUN,
        }.get(value, cls.INCONCLUSIVE)


class ExecutionDecision(Enum):
    """What the selector does with a validation result (HDB-140)."""

    OMIT = "omit"
    EXECUTE = "execute"
    WIDEN = "widen"


def decide_execution(result: ValidationResult) -> ExecutionDecision:
    """Map every validation result to its execution decision (HDB-140).

    Exhaustive over :class:`ValidationResult`:

    - ``PASS`` -> ``omit``: a positively observed suite may be
      omitted (in the enforce gate this still requires the separate
      compilation-key and binding matches; omission is never granted
      by the result alone).
    - ``FAIL`` -> ``widen``: a failure is never omitted; run broad.
    - ``NOT_RUN`` -> ``execute``: run what did not run.
    - ``INCONCLUSIVE`` -> ``widen``: fail safe to broad coverage;
      an unobserved or unrecognized result cannot support narrowing.
    """
    if not isinstance(result, ValidationResult):
        raise TypeError(
            f"decide_execution expects a ValidationResult, got {type(result).__name__}"
        )
    if result is ValidationResult.PASS:
        return ExecutionDecision.OMIT
    if result is ValidationResult.FAIL:
        return ExecutionDecision.WIDEN
    if result is ValidationResult.NOT_RUN:
        return ExecutionDecision.EXECUTE
    return ExecutionDecision.WIDEN


def lockfile_digest(lockfile: Path) -> str:
    digest = hashlib.sha256()
    digest.update(lockfile.read_bytes())
    return digest.hexdigest()


def current_toolchain() -> str:
    override = os.environ.get("HDB126_TOOLCHAIN")
    if override:
        return override.strip()
    try:
        out = subprocess.run(
            ["rustc", "--version"],
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        first = out.stdout.strip().splitlines()[0] if out.stdout.strip() else ""
        return first.strip()
    except (OSError, subprocess.TimeoutExpired):
        return "unknown"


def _normalize_features(features: str) -> str:
    return ",".join(
        sorted(part.strip() for part in features.split(",") if part.strip())
    )


def _lockfile_digest_or_missing(lockfile: Path) -> str:
    try:
        return lockfile_digest(lockfile)
    except OSError:
        return "missing"


def current_cache_key(
    profile: str = "debug",
    features: str = "",
    lockfile: Path | None = None,
    toolchain: str | None = None,
) -> dict[str, str]:
    """Build the compatibility key for reusing a previous compilation."""
    lockfile = lockfile or REPO_ROOT / "Cargo.lock"
    return {
        "toolchain": toolchain if toolchain is not None else current_toolchain(),
        "profile": profile,
        "features": _normalize_features(features),
        "lockfile": _lockfile_digest_or_missing(lockfile),
    }


def effective_environment(
    profile: str = "debug",
    features: str = "",
    toolchain: str | None = None,
    lockfile_digest_value: str | None = None,
    lockfile: Path | None = None,
) -> dict[str, Any]:
    """Effective environment that can change what a run concludes.

    Captures the compilation configuration plus the build-affecting
    environment variables, so two runs under different effective
    environments are never treated as the same evidence.
    """
    if lockfile_digest_value is None:
        lockfile_digest_value = _lockfile_digest_or_missing(
            lockfile or REPO_ROOT / "Cargo.lock"
        )
    return {
        "toolchain": toolchain if toolchain is not None else current_toolchain(),
        "profile": profile,
        "features": _normalize_features(features),
        "lockfile": lockfile_digest_value,
        "env": {name: os.environ.get(name, "") for name in EFFECTIVE_ENV_VARS},
    }


def _canonical_fingerprint(payload: Any) -> str:
    canonical = json.dumps(payload, sort_keys=True, ensure_ascii=False)
    return hashlib.sha256(canonical.encode("utf-8")).hexdigest()


def environment_fingerprint(effective_env: dict[str, Any]) -> str:
    """Fingerprint of an effective-environment record."""
    return _canonical_fingerprint(effective_env)


def _environment_fingerprint_of(value: Any) -> str | None:
    if isinstance(value, str):
        return value
    if isinstance(value, dict):
        return environment_fingerprint(value)
    return None


def selector_fingerprint(selector: str = SELECTOR_ID) -> str:
    """Fingerprint of the selector identity and its suite commands.

    Changing what a suite runs (or the selector version) changes
    this digest, which invalidates evidence produced before it.
    """
    return _canonical_fingerprint(
        {"selector": selector, "commands": SUITE_COMMANDS}
    )


def current_compilation_key(
    profile: str = "debug",
    features: str = "",
    lockfile: Path | None = None,
    toolchain: str | None = None,
) -> dict[str, Any]:
    """Compilation-reuse key: cache axes plus effective environment.

    This key alone never proves acceptance (HDB-129); acceptance
    additionally binds per-suite results to an exact revision
    binding (see :func:`build_binding`).
    """
    cache = current_cache_key(profile, features, lockfile, toolchain)
    environment = effective_environment(
        profile, features, cache["toolchain"], cache["lockfile"]
    )
    return {
        **cache,
        "environmentFingerprint": environment_fingerprint(environment),
        "effectiveEnvironment": environment,
    }


def classify_result(value: Any) -> str:
    """Classify one suite result as pass, fail, not-run, unknown/absent."""
    if value is None:
        return "absent"
    normalized = str(value).strip().lower()
    if normalized in POSITIVE_RESULTS:
        return "pass"
    if normalized in NOT_RUN_RESULTS:
        return "not-run"
    if normalized in FAIL_RESULTS:
        return "fail"
    return "unknown"


def assess_cache(
    stored: dict[str, Any] | None, current: dict[str, str]
) -> dict[str, Any]:
    """Reject reuse when any key axis differs from the stored key."""
    if stored is None:
        return {
            "compatible": False,
            "mismatchedAxes": list(CACHE_AXES),
            "action": "reject-reuse",
            "reason": "no-stored-cache-key",
        }
    mismatched = [
        axis for axis in CACHE_AXES if str(stored.get(axis, "")) != current[axis]
    ]
    return {
        "compatible": not mismatched,
        "mismatchedAxes": mismatched,
        "action": "reuse" if not mismatched else "reject-reuse",
        "reason": "key-match" if not mismatched else "key-mismatch",
    }


def assess_compilation(
    stored: dict[str, Any] | None, current: dict[str, Any]
) -> dict[str, Any]:
    """Reject compilation reuse when any compilation axis differs.

    Unlike :func:`assess_cache` (configuration axes only), this also
    covers the effective-environment fingerprint. A stored key from
    before HDB-129 has no environment fingerprint and therefore
    mismatches (fail-safe: rebuild instead of reusing blindly).
    """
    if stored is None:
        return {
            "compatible": False,
            "mismatchedAxes": list(COMPILATION_AXES),
            "action": "reject-reuse",
            "reason": "no-stored-compilation-key",
        }
    mismatched = [
        axis
        for axis in COMPILATION_AXES
        if str(stored.get(axis, "")) != str(current.get(axis, ""))
    ]
    return {
        "compatible": not mismatched,
        "mismatchedAxes": mismatched,
        "action": "reuse" if not mismatched else "reject-reuse",
        "reason": "key-match" if not mismatched else "key-mismatch",
    }


def load_json_file(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def _is_excluded_path(path: str) -> bool:
    """Paths the selector never treats as change input (build output)."""
    return path == "target" or path.startswith("target/")


def _unique_paths(paths: list[str]) -> list[str]:
    seen: set[str] = set()
    unique: list[str] = []
    for path in paths:
        if path and path not in seen and not _is_excluded_path(path):
            seen.add(path)
            unique.append(path)
    return unique


def _run_git(repo: Path, args: list[str]) -> tuple[int, str, str]:
    """Run a read-only git command; return (returncode, stdout, stderr).

    Output is decoded with surrogateescape so unusual path bytes
    survive; ``-z`` parsing downstream splits on NUL, which keeps
    paths containing spaces (or newlines) intact.
    """
    try:
        out = subprocess.run(
            ["git", "-C", str(repo), *args],
            capture_output=True,
            text=True,
            errors="surrogateescape",
            timeout=GIT_TIMEOUT_S,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        return 127, "", f"{type(error).__name__}: {error}"
    return out.returncode, out.stdout, out.stderr


def _git_failure_detail(stderr: str) -> str:
    first = next((line.strip() for line in stderr.splitlines() if line.strip()), "")
    return first[:200]


def _parse_name_status_z(data: str) -> list[str]:
    """Parse ``git diff --name-status -z`` output.

    Records are NUL-separated: a status token, then one path -- or
    two (original, final) for renames/copies (``R100``/``C087``).
    A rename therefore contributes both paths and a deletion its
    path, so no affected route is lost.
    """
    tokens = [token for token in data.split("\0") if token]
    paths: list[str] = []
    index = 0
    while index < len(tokens):
        status = tokens[index]
        index += 1
        if status[0] in ("R", "C"):
            if index + 1 < len(tokens):
                paths.extend((tokens[index], tokens[index + 1]))
                index += 2
        elif index < len(tokens):
            paths.append(tokens[index])
            index += 1
    return paths


def _parse_paths_z(data: str) -> list[str]:
    return [token for token in data.split("\0") if token]


def _provider_result(
    name: str,
    status: str,
    files: list[str] | None = None,
    reason: str | None = None,
    base_ref: str | None = None,
    merge_base: str | None = None,
    shallow: bool = False,
) -> dict[str, Any]:
    return {
        "name": name,
        "status": status,
        "files": list(files or []),
        "reason": reason,
        "baseRef": base_ref,
        "mergeBase": merge_base,
        "shallow": shallow,
    }


def local_changes(repo: Path) -> dict[str, Any]:
    """Local provider: staged + pending + untracked of one worktree.

    Staged is the index against HEAD; pending is the worktree against
    the index; untracked honours ignore rules. Renames staged in the
    index contribute original and final paths. Linked worktrees each
    report their own index/worktree through ``git -C <worktree>``.
    """
    files: list[str] = []
    for label, args in (
        ("staged", ["diff", "--cached", "--name-status", "-z", "-M", "-C"]),
        ("pending", ["diff", "--name-status", "-z", "-M", "-C"]),
    ):
        returncode, stdout, stderr = _run_git(repo, args)
        if returncode != 0:
            return _provider_result(
                "local",
                "failed",
                reason=f"provider-git-failed:local:{label}:"
                f"{_git_failure_detail(stderr)}",
            )
        files.extend(_parse_name_status_z(stdout))
    returncode, stdout, stderr = _run_git(
        repo, ["ls-files", "--others", "--exclude-standard", "--full-name", "-z"]
    )
    if returncode != 0:
        return _provider_result(
            "local",
            "failed",
            reason="provider-git-failed:local:untracked:"
            f"{_git_failure_detail(stderr)}",
        )
    files.extend(_parse_paths_z(stdout))
    return _provider_result("local", "ok", files=_unique_paths(files))


def committed_changes(
    repo: Path, base_ref: str | None, name: str
) -> dict[str, Any]:
    """Committed provider: tree diff from merge-base(base, HEAD)..HEAD.

    Used for the ``agent`` (current branch) and ``pr`` (pull-request
    head) providers; they differ only in the base ref the caller
    designates. Only local refs/objects are read -- no network.

    Failure motives (each widens the caller to broad coverage):

    - ``provider-git-failed:<name>:…`` -- Git could not answer.
    - ``provider-shallow-clone:<name>:…`` -- shallow repositories
      cannot prove the true merge-base (parent history is grafted),
      so committed evidence is treated as insufficient.
    - ``provider-base-missing:<name>:<ref>`` -- the designated base
      ref does not resolve locally (or no candidate ref exists).
    - ``provider-base-missing:<name>:no-merge-base-with-<ref>`` --
      base and HEAD share no ancestor.
    """
    returncode, stdout, stderr = _run_git(
        repo, ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]
    )
    if returncode != 0:
        return _provider_result(
            name,
            "failed",
            reason=f"provider-git-failed:{name}:HEAD:"
            f"{_git_failure_detail(stderr)}",
        )
    returncode, stdout, stderr = _run_git(
        repo, ["rev-parse", "--is-shallow-repository"]
    )
    if returncode != 0:
        return _provider_result(
            name,
            "failed",
            reason=f"provider-git-failed:{name}:shallow-check:"
            f"{_git_failure_detail(stderr)}",
        )
    shallow = stdout.strip() == "true"
    if shallow:
        return _provider_result(
            name,
            "failed",
            reason=f"provider-shallow-clone:{name}:merge-base-unprovable",
            shallow=True,
        )
    resolved_base = base_ref
    if resolved_base is None:
        resolved_base = next(
            (
                candidate
                for candidate in DEFAULT_BASE_CANDIDATES
                if _run_git(
                    repo,
                    ["rev-parse", "--verify", "--quiet", f"{candidate}^{{commit}}"],
                )[0]
                == 0
            ),
            None,
        )
        if resolved_base is None:
            return _provider_result(
                name,
                "failed",
                reason=f"provider-base-missing:{name}:no-candidate-ref:"
                + ",".join(DEFAULT_BASE_CANDIDATES),
            )
    else:
        returncode, _stdout, stderr = _run_git(
            repo, ["rev-parse", "--verify", "--quiet", f"{resolved_base}^{{commit}}"]
        )
        if returncode != 0:
            return _provider_result(
                name,
                "failed",
                reason=f"provider-base-missing:{name}:{resolved_base}",
                base_ref=resolved_base,
            )
    returncode, stdout, stderr = _run_git(repo, ["merge-base", "HEAD", resolved_base])
    merge_base = stdout.strip()
    if returncode != 0 or not merge_base:
        return _provider_result(
            name,
            "failed",
            reason=f"provider-base-missing:{name}:no-merge-base-with-{resolved_base}",
            base_ref=resolved_base,
        )
    returncode, stdout, stderr = _run_git(
        repo, ["diff", "--name-status", "-z", "-M", "-C", merge_base, "HEAD"]
    )
    if returncode != 0:
        return _provider_result(
            name,
            "failed",
            reason=f"provider-git-failed:{name}:diff:"
            f"{_git_failure_detail(stderr)}",
            base_ref=resolved_base,
            merge_base=merge_base,
        )
    return _provider_result(
        name,
        "ok",
        files=_unique_paths(_parse_name_status_z(stdout)),
        base_ref=resolved_base,
        merge_base=merge_base,
    )


def agent_changes(repo: Path, base_ref: str | None = None) -> dict[str, Any]:
    """Agent-branch provider: branch commits since the merge-base."""
    return committed_changes(repo, base_ref, "agent")


def pr_changes(repo: Path, base_ref: str | None = None) -> dict[str, Any]:
    """PR provider: head commits since the merge-base with the base ref."""
    return committed_changes(repo, base_ref, "pr")


def resolve_changed_files(
    explicit: list[str],
    repo: Path | None = None,
    base_ref: str | None = None,
    provider: str = "auto",
) -> dict[str, Any]:
    """Resolve changed files plus provider evidence and failure motives.

    Precedence: ``--files`` argument, then ``$HDB126_CHANGED_FILES``,
    then git providers. Git modes union committed (merge-base) files
    with local files, committed first. Any provider failure adds its
    motive to ``broadTriggers`` so the caller widens instead of
    silently selecting from incomplete evidence.
    """
    if provider not in PROVIDER_MODES:
        raise ValueError(f"unknown provider mode: {provider}")
    target_repo = repo or REPO_ROOT
    if explicit:
        files: list[str] = []
        for item in explicit:
            files.extend(part.strip() for part in item.split(",") if part.strip())
        return {
            "files": files,
            "broadTriggers": [],
            "providers": [_provider_result("explicit", "ok", files=files)],
            "repo": str(target_repo),
            "providerMode": provider,
        }
    env_value = os.environ.get("HDB126_CHANGED_FILES", "")
    if env_value.strip():
        files = [part.strip() for part in env_value.split(",") if part.strip()]
        return {
            "files": files,
            "broadTriggers": [],
            "providers": [_provider_result("env", "ok", files=files)],
            "repo": str(target_repo),
            "providerMode": provider,
        }
    providers: list[dict[str, Any]] = []
    if provider in ("auto", "agent"):
        providers.append(agent_changes(target_repo, base_ref))
    elif provider == "pr":
        providers.append(pr_changes(target_repo, base_ref))
    providers.append(local_changes(target_repo))
    files = _unique_paths(
        [path for result in providers for path in result["files"]]
    )
    return {
        "files": files,
        "broadTriggers": [
            result["reason"]
            for result in providers
            if result["status"] == "failed" and result["reason"]
        ],
        "providers": providers,
        "repo": str(target_repo),
        "providerMode": provider,
    }


def derive_changed_files(
    explicit: list[str],
    repo: Path | None = None,
    base_ref: str | None = None,
    provider: str = "auto",
) -> list[str]:
    """Resolve changed files from args, environment, then git providers.

    Compatibility wrapper over :func:`resolve_changed_files` for
    callers that only need the file list; failure motives are
    available from the resolution record.
    """
    return resolve_changed_files(explicit, repo, base_ref, provider)["files"]


def change_fingerprint(repo: Path | None, changed_files: list[str]) -> str:
    """Content fingerprint of the changed paths under ``repo``.

    Each sorted path contributes its name plus either its file
    bytes, an ``absent`` marker (deleted or renamed-away path inside
    an existing repo) or a ``path-only`` marker (no repo given, so
    content cannot prove anything). Editing a changed file after
    evidence was produced therefore changes the fingerprint even
    when the candidate revision (HEAD) is unchanged.
    """
    digest = hashlib.sha256()
    repo_path = Path(repo) if repo is not None else None
    for path in sorted(set(changed_files)):
        digest.update(path.encode("utf-8", "surrogateescape"))
        digest.update(b"\0")
        file_path = repo_path / path if repo_path is not None else None
        if file_path is not None and file_path.is_file():
            digest.update(b"file\0")
            try:
                digest.update(file_path.read_bytes())
            except OSError as error:
                digest.update(
                    f"unreadable:{type(error).__name__}".encode("utf-8")
                )
        elif repo_path is not None and repo_path.exists():
            digest.update(b"absent\0")
        else:
            digest.update(b"path-only\0")
        digest.update(b"\0")
    return digest.hexdigest()


def build_binding(
    *,
    base: str,
    candidate: str,
    changed_files: list[str],
    selected_suites: list[str],
    effective_env: dict[str, Any],
    repo: Path | None = None,
    fingerprint: str | None = None,
    selector: str = SELECTOR_ID,
) -> dict[str, Any]:
    """Bind acceptance to one exact base/candidate/change/selection.

    The binding is the acceptance-side identity (HDB-129): evidence
    produced for a different binding never covers the current
    candidate, even under an identical toolchain.
    """
    return {
        "base": str(base),
        "candidate": str(candidate),
        "changeFingerprint": fingerprint
        or change_fingerprint(repo, changed_files),
        "changedFiles": sorted(set(changed_files)),
        "selectedSuites": sorted(set(selected_suites)),
        "selector": selector,
        "selectorFingerprint": selector_fingerprint(selector),
        "environmentFingerprint": environment_fingerprint(effective_env),
        "effectiveEnvironment": effective_env,
    }


def _resolve_commit(repo: Path, ref: str | None) -> str | None:
    if not ref:
        return None
    returncode, stdout, _stderr = _run_git(
        repo, ["rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}"]
    )
    if returncode != 0:
        return None
    resolved = stdout.strip()
    return resolved or None


def resolve_revisions(
    repo: Path,
    providers: list[dict[str, Any]] | None,
    base_ref: str | None = None,
    base_revision: str | None = None,
    candidate_revision: str | None = None,
) -> tuple[str, str]:
    """Resolve exact (base, candidate) revision strings, best effort.

    Preference: explicit overrides, then the committed provider's
    merge-base (base) / HEAD (candidate), then the named ref. Any
    value that cannot be proven resolves to ``unknown`` so that
    evidence and enforcement only agree when both sides saw the
    same provable revisions.
    """
    candidate = (
        candidate_revision or _resolve_commit(repo, "HEAD") or "unknown"
    )
    base = (
        base_revision
        or next(
            (
                result.get("mergeBase")
                for result in providers or []
                if result.get("status") == "ok" and result.get("mergeBase")
            ),
            None,
        )
        or _resolve_commit(repo, base_ref)
        or base_ref
        or "unknown"
    )
    return str(base), str(candidate)


def _suite_order(suites: set[str]) -> list[str]:
    ordered = [suite for suite in PIPELINE_SUITES if suite in suites]
    ordered += [
        suite for suite in SUITE_COMMANDS if suite in suites and suite not in ordered
    ]
    ordered += sorted(suite for suite in suites if suite not in ordered)
    return ordered


def compare_candidate_base(
    candidate_results: dict[str, str],
    base_results: dict[str, str],
    candidate_suites: list[str],
    candidate_commands: dict[str, str] | None = None,
    base_commands: dict[str, str] | None = None,
    candidate_environment: Any = None,
    base_environment: Any = None,
) -> dict[str, Any]:
    """Compare the candidate run against the base (full) run.

    The candidate side is the impact-selected execution; the base
    side is the full-suite execution used as reference oracle. Both
    must run under the same effective environment for the
    comparison to mean anything: when environments are supplied
    and differ, the verdict is FAIL with ``environmentMismatch``.

    Every suite in the union gets one row attaching the candidate
    and base commands and results plus a status. Suites with no
    candidate result (selected but not executed), no base result,
    or a NOT_RUN result on either side are listed separately in
    ``notRun`` and fail the verdict: absence is never agreement
    (this closes the DT-16 minor where a selected suite missing
    from the selected results passed silently).
    """
    candidate_commands = candidate_commands or {}
    base_commands = base_commands or {}
    if candidate_environment is None and base_environment is None:
        same_environment = True
    elif candidate_environment is None or base_environment is None:
        same_environment = False
    else:
        same_environment = _environment_fingerprint_of(
            candidate_environment
        ) == _environment_fingerprint_of(base_environment)
    candidate_set = set(candidate_suites)
    universe = _suite_order(
        candidate_set | set(candidate_results) | set(base_results)
    )
    rows: list[dict[str, Any]] = []
    not_run: list[dict[str, Any]] = []
    for suite in universe:
        candidate_result = candidate_results.get(suite)
        base_result = base_results.get(suite)
        candidate_class = classify_result(candidate_result)
        base_class = classify_result(base_result)
        in_candidate = suite in candidate_set
        if in_candidate and candidate_class == "absent":
            status = "candidate-absent"
        elif in_candidate and base_class == "absent":
            status = "base-absent"
        elif not in_candidate and base_class == "absent":
            status = "base-absent"
        elif "not-run" in (candidate_class, base_class) and (
            in_candidate or base_class == "not-run"
        ):
            status = "not-run"
        elif "unknown" in (candidate_class, base_class):
            status = "unknown-result"
        elif in_candidate and candidate_class != base_class:
            status = "disagree"
        elif not in_candidate:
            status = "reference-pass" if base_class == "pass" else "reference-fail"
        elif candidate_class == base_class == "pass":
            status = "agree-pass"
        else:
            status = "agree-fail"
        if candidate_class == "not-run" or (
            candidate_class == "absent" and in_candidate
        ):
            not_run.append(
                {"suite": suite, "side": "candidate", "result": candidate_result}
            )
        if base_class == "not-run" or (
            base_class == "absent" and (in_candidate or suite in candidate_results)
        ):
            not_run.append(
                {"suite": suite, "side": "base", "result": base_result}
            )
        rows.append(
            {
                "suite": suite,
                "candidateResult": candidate_result,
                "baseResult": base_result,
                "candidateClass": candidate_class,
                "baseClass": base_class,
                "candidateCommand": candidate_commands.get(suite)
                or SUITE_COMMANDS.get(suite),
                "baseCommand": base_commands.get(suite)
                or SUITE_COMMANDS.get(suite),
                "status": status,
            }
        )
    unjustified = sorted(
        suite
        for suite, conclusion in base_results.items()
        if classify_result(conclusion) == "fail"
        and suite not in candidate_results
    )
    disagreements = sorted(
        row["suite"] for row in rows if row["status"] == "disagree"
    )
    missing_candidate = sorted(
        suite for suite in candidate_set if suite not in candidate_results
    )
    missing_base = sorted(
        suite
        for suite in candidate_set
        if suite in candidate_results and suite not in base_results
    )
    unclassified = sorted(
        {
            row["suite"]
            for row in rows
            if "unknown" in (row["candidateClass"], row["baseClass"])
        }
    )
    verdict = (
        "PASS"
        if same_environment
        and not unjustified
        and not disagreements
        and not missing_candidate
        and not missing_base
        and not not_run
        and not unclassified
        else "FAIL"
    )
    return {
        "verdict": verdict,
        "sameEnvironment": same_environment,
        "environmentMismatch": not same_environment,
        "rows": rows,
        "notRun": not_run,
        "notRunSuites": sorted({entry["suite"] for entry in not_run}),
        "unjustifiedOmissions": unjustified,
        "selectedDisagreements": disagreements,
        "missingCandidateSuites": missing_candidate,
        "missingBaseSuites": missing_base,
        "unclassifiedSuites": unclassified,
    }


def compare_shadow(
    selected_results: dict[str, str],
    full_results: dict[str, str],
    selected_suites: list[str],
    selected_commands: dict[str, str] | None = None,
    full_commands: dict[str, str] | None = None,
    candidate_environment: Any = None,
    base_environment: Any = None,
) -> dict[str, Any]:
    """Compare selected conclusions against the full suite (shadow mode).

    Compatibility wrapper over :func:`compare_candidate_base`: the
    selected run is the candidate side and the full run
    is the base side. A selected suite absent from
    ``selected_results`` (or NOT_RUN there) now fails the verdict
    and is listed in ``missingSelectedSuites`` / ``notRunSuites``.
    """
    comparison = compare_candidate_base(
        selected_results,
        full_results,
        selected_suites,
        selected_commands,
        full_commands,
        candidate_environment,
        base_environment,
    )
    return {
        "verdict": comparison["verdict"],
        "selectedSuites": selected_suites,
        "selectedResults": selected_results,
        "fullResults": full_results,
        "unjustifiedOmissions": comparison["unjustifiedOmissions"],
        "selectedDisagreements": comparison["selectedDisagreements"],
        "missingSelectedSuites": comparison["missingCandidateSuites"],
        "missingFullResults": comparison["missingBaseSuites"],
        "notRunSuites": comparison["notRunSuites"],
        "unclassifiedSuites": comparison["unclassifiedSuites"],
        "sameEnvironment": comparison["sameEnvironment"],
        "comparison": comparison,
    }


def build_acceptance_evidence(
    binding: dict[str, Any],
    compilation_key: dict[str, Any],
    selected_results: dict[str, str],
    full_results: dict[str, str],
    selected_suites: list[str],
    candidate_commands: dict[str, str] | None = None,
    base_commands: dict[str, str] | None = None,
    candidate_environment: Any = None,
    base_environment: Any = None,
) -> dict[str, Any]:
    """Build format-2 acceptance evidence (HDB-129).

    Separates the three things the pre-HDB-129 format conflated:
    the compilation key (``compilationKey``/``cacheKey``), the exact
    revision binding (``binding``), and the per-suite acceptance
    results (``suites``, each with its command, candidate result
    and base result). ``coveredSuites`` lists only suites whose
    candidate and base results are both positive; what was not
    executed is kept apart in ``notRun``.
    """
    comparison = compare_candidate_base(
        selected_results,
        full_results,
        selected_suites,
        candidate_commands,
        base_commands,
        candidate_environment,
        base_environment,
    )
    candidate_set = set(selected_suites)
    suites: dict[str, Any] = {}
    covered: list[str] = []
    for row in comparison["rows"]:
        suite = row["suite"]
        command = row["baseCommand"] or row["candidateCommand"]
        suites[suite] = {
            "result": row["baseResult"],
            "candidateResult": row["candidateResult"],
            "command": command,
            "candidateCommand": row["candidateCommand"],
            "baseCommand": row["baseCommand"],
            "status": row["status"],
        }
        candidate_ok = row["candidateClass"] == "pass" or (
            row["candidateClass"] == "absent" and suite not in candidate_set
        )
        if row["baseClass"] == "pass" and candidate_ok and command:
            covered.append(suite)
    return {
        "format": EVIDENCE_FORMAT,
        "verdict": comparison["verdict"],
        "selector": binding.get("selector", SELECTOR_ID),
        "binding": binding,
        "compilationKey": compilation_key,
        "cacheKey": compilation_key,
        "selectedSuites": list(selected_suites),
        "selectedResults": selected_results,
        "fullResults": full_results,
        "suites": suites,
        "coveredSuites": covered,
        "notRun": comparison["notRun"],
        "notRunSuites": comparison["notRunSuites"],
        "unjustifiedOmissions": comparison["unjustifiedOmissions"],
        "selectedDisagreements": comparison["selectedDisagreements"],
        "missingSelectedSuites": comparison["missingCandidateSuites"],
        "missingFullResults": comparison["missingBaseSuites"],
        "sameEnvironment": comparison["sameEnvironment"],
        "comparison": comparison,
    }


def assess_acceptance(
    evidence: Any,
    binding: dict[str, Any] | None,
    compilation_key: dict[str, Any],
    required_suites: list[str] | None = None,
) -> dict[str, Any]:
    """Assess acceptance evidence against the current contracts.

    Returns covered/uncovered suites separately: a suite is covered
    only when the evidence for it is positive on both sides (base
    result, plus candidate result for selected suites) and carries
    the command that produced it. Absence, failure, NOT_RUN,
    unclassified results and missing commands all leave the suite
    uncovered with a traceable reason.

    Each required suite also gets a ``decisions`` entry (HDB-140):
    the observed :class:`ValidationResult` and the
    :class:`ExecutionDecision` the assessment derives from it --
    ``omit`` only for covered suites, ``execute`` for suites that
    did not run (or ran without a recorded command), and ``widen``
    for failures and inconclusive observations. Decisions are
    derived while assessing, never stored in the evidence, so
    pre-HDB-140 format-2 evidence is decided exactly as before.
    """
    if required_suites is None:
        selected = list(binding.get("selectedSuites", [])) if binding else []
        required_suites = _suite_order(set(PIPELINE_SUITES) | set(selected))
    assessment: dict[str, Any] = {
        "coveredSuites": [],
        "uncoveredSuites": list(required_suites),
        "uncovered": [
            {"suite": suite, "reason": "absent"} for suite in required_suites
        ],
        "mismatchedCompilationAxes": [],
        "mismatchedBindingAxes": [],
        "formatOk": False,
        "bindingMatches": False,
        "compilationCompatible": False,
        "decisions": [
            {
                "suite": suite,
                "result": ValidationResult.INCONCLUSIVE.value,
                "decision": ExecutionDecision.WIDEN.value,
            }
            for suite in required_suites
        ],
    }
    if not isinstance(evidence, dict) or evidence.get("format") != EVIDENCE_FORMAT:
        return assessment
    assessment["formatOk"] = True
    if binding is None:
        return assessment
    stored_compilation = evidence.get("compilationKey") or evidence.get("cacheKey") or {}
    mismatched_compilation = [
        axis
        for axis in COMPILATION_AXES
        if str(stored_compilation.get(axis, ""))
        != str(compilation_key.get(axis, ""))
    ]
    assessment["mismatchedCompilationAxes"] = mismatched_compilation
    assessment["compilationCompatible"] = not mismatched_compilation
    stored_binding = evidence.get("binding") or {}
    mismatched_binding: list[str] = []
    for axis in BINDING_AXES:
        if axis == "selectedSuites":
            stored_value = sorted(stored_binding.get(axis) or [])
            current_value = sorted(binding.get(axis) or [])
        elif axis in ("selectorFingerprint", "environmentFingerprint"):
            stored_value = stored_binding.get(axis, "")
            current_value = binding.get(axis, "")
        else:
            stored_value = str(stored_binding.get(axis, ""))
            current_value = str(binding.get(axis, ""))
        if stored_value != current_value:
            mismatched_binding.append(axis)
    assessment["mismatchedBindingAxes"] = mismatched_binding
    assessment["bindingMatches"] = not mismatched_binding
    selected_set = set(binding.get("selectedSuites") or [])
    suites_map = evidence.get("suites") or {}
    covered: list[str] = []
    uncovered: list[dict[str, str]] = []
    decisions: list[dict[str, str]] = []
    for suite in required_suites:
        entry = suites_map.get(suite) if isinstance(suites_map, dict) else None
        if not isinstance(entry, dict):
            uncovered.append({"suite": suite, "reason": "absent"})
            decisions.append(
                {
                    "suite": suite,
                    "result": ValidationResult.INCONCLUSIVE.value,
                    "decision": ExecutionDecision.WIDEN.value,
                }
            )
            continue
        base_class = classify_result(entry.get("result"))
        candidate_present = entry.get("candidateResult") is not None
        candidate_class = classify_result(entry.get("candidateResult"))
        classes = [base_class]
        if candidate_present:
            classes.append(candidate_class)
        # Observed result (HDB-140), in the same precedence the
        # uncovered reasons below use: absent base first, then
        # NOT_RUN, FAIL and unknown, then a missing candidate result
        # for a selected suite. Missing command does not change the
        # observation; it changes the decision (see below).
        if base_class == "absent":
            suite_result = ValidationResult.INCONCLUSIVE
        elif "not-run" in classes:
            suite_result = ValidationResult.NOT_RUN
        elif "fail" in classes:
            suite_result = ValidationResult.FAIL
        elif "unknown" in classes:
            suite_result = ValidationResult.INCONCLUSIVE
        elif suite in selected_set and candidate_class != "pass":
            suite_result = ValidationResult.INCONCLUSIVE
        elif base_class != "pass":
            suite_result = ValidationResult.INCONCLUSIVE
        else:
            suite_result = ValidationResult.PASS
        if not entry.get("command"):
            uncovered.append({"suite": suite, "reason": "missing-command"})
        elif base_class == "absent":
            uncovered.append({"suite": suite, "reason": "absent"})
        elif "not-run" in classes:
            uncovered.append({"suite": suite, "reason": "not-run"})
        elif "fail" in classes:
            uncovered.append({"suite": suite, "reason": "fail"})
        elif "unknown" in classes:
            uncovered.append({"suite": suite, "reason": "unknown-result"})
        elif suite in selected_set and candidate_class != "pass":
            uncovered.append({"suite": suite, "reason": "candidate-absent"})
        elif base_class != "pass":
            uncovered.append({"suite": suite, "reason": "absent"})
        else:
            covered.append(suite)
        # Execution decision (HDB-140): covered suites omit via
        # decide_execution(PASS); suites that did not run -- or ran
        # without a recorded command (a PASS observation that still
        # cannot cover) -- execute; failures and inconclusive
        # observations widen through decide_execution.
        if suite in covered:
            suite_decision = decide_execution(suite_result)
        elif suite_result in (ValidationResult.NOT_RUN, ValidationResult.PASS):
            suite_decision = ExecutionDecision.EXECUTE
        else:
            suite_decision = decide_execution(suite_result)
        decisions.append(
            {
                "suite": suite,
                "result": suite_result.value,
                "decision": suite_decision.value,
            }
        )
    assessment["coveredSuites"] = covered
    assessment["uncovered"] = uncovered
    assessment["uncoveredSuites"] = [item["suite"] for item in uncovered]
    assessment["decisions"] = decisions
    return assessment


def render_plan_text(
    plan: dict[str, Any],
    cache: dict[str, Any],
    mode: str,
    providers: list[dict[str, Any]] | None = None,
    binding: dict[str, Any] | None = None,
) -> str:
    lines = [
        f"IMPACT-SELECT mode={mode} selection={plan['mode']}",
        "CHANGED " + (",".join(plan["changedFiles"]) or "(none)"),
    ]
    for result in providers or []:
        if result["status"] == "ok":
            lines.append(
                f"PROVIDER {result['name']} status=ok "
                f"files={','.join(result['files']) or '(none)'} "
                f"base={result['baseRef'] or '-'} "
                f"merge-base={result['mergeBase'] or '-'} "
                f"shallow={str(result['shallow']).lower()}"
            )
        else:
            lines.append(
                f"PROVIDER {result['name']} status=failed "
                f"reason={result['reason']} "
                f"shallow={str(result['shallow']).lower()}"
            )
    for trigger in plan["broadTriggers"]:
        lines.append(f"BROAD-TRIGGER {trigger}")
    for decision in plan["decisions"]:
        mark = "SELECT" if decision["selected"] else "SKIP"
        reasons = ";".join(decision["reasons"]) or "no-reason"
        lines.append(f"{mark} {decision['suite']} :: {reasons}")
        lines.append(f"  command: {decision['command']}")
    if cache["compatible"]:
        lines.append("CACHE reuse: stored key matches current key on all axes")
    else:
        axes = ",".join(cache["mismatchedAxes"]) or "none"
        lines.append(
            f"CACHE-REJECT axes={axes} reason={cache['reason']} "
            "action=cold-rebuild-required"
        )
    if binding is not None:
        lines.append(
            f"BINDING base={binding['base']} candidate={binding['candidate']} "
            f"change-fingerprint={binding['changeFingerprint']} "
            f"selected={','.join(binding['selectedSuites']) or '(none)'} "
            f"selector={binding['selector']}"
        )
        lines.append(
            f"ENVIRONMENT fingerprint={binding['environmentFingerprint']}"
        )
    if mode == "shadow":
        lines.append(
            "NOTE shadow mode: the pipeline still runs every stage; "
            "this plan is advisory until shadow evidence authorizes omission"
        )
    return "\n".join(lines)


def enforce_refusal(
    evidence_path: Path | None,
    current_key: dict[str, Any],
    binding: dict[str, Any] | None = None,
    required_suites: list[str] | None = None,
) -> str | None:
    """Return a refusal reason unless acceptance evidence covers omission.

    ``current_key`` is the compilation key (see
    :func:`current_compilation_key`); ``binding`` is the exact
    acceptance binding for the candidate under enforcement (see
    :func:`build_binding`). Both contracts must hold: a matching
    compilation key with evidence bound to another revision,
    selection or pre-change tree is refused, as is pre-HDB-129
    evidence, a non-PASS verdict, or any required suite the
    evidence does not positively cover (absent, failed or NOT_RUN
    suites are never covered).
    """
    if evidence_path is None:
        return "no-shadow-evidence-presented"
    try:
        evidence = load_json_file(evidence_path)
    except (OSError, json.JSONDecodeError) as error:
        return f"shadow-evidence-unreadable:{error}"
    if not isinstance(evidence, dict):
        return "shadow-evidence-format-legacy"
    evidence_format = evidence.get("format")
    if evidence_format is None:
        return "shadow-evidence-format-legacy"
    if evidence_format != EVIDENCE_FORMAT:
        return f"shadow-evidence-format-unsupported:{evidence_format}"
    # HDB-140: the stored verdict is an observed validation result;
    # omission is gated on the execution decision derived from it
    # (only PASS decides omit), never on the raw string alone.
    verdict_result = ValidationResult.from_verdict(evidence.get("verdict"))
    if decide_execution(verdict_result) is not ExecutionDecision.OMIT:
        return "shadow-evidence-not-pass"
    if binding is None:
        return "shadow-evidence-binding-missing"
    assessment = assess_acceptance(
        evidence, binding, current_key, required_suites
    )
    if assessment["mismatchedCompilationAxes"]:
        return "shadow-evidence-key-mismatch:" + ",".join(
            assessment["mismatchedCompilationAxes"]
        )
    if assessment["mismatchedBindingAxes"]:
        return "shadow-evidence-binding-mismatch:" + ",".join(
            assessment["mismatchedBindingAxes"]
        )
    if assessment["uncovered"]:
        details = ",".join(
            f"{item['suite']}:{item['reason']}"
            for item in assessment["uncovered"]
        )
        return f"shadow-evidence-not-covered:{details}"
    return None


def decide_gate(
    suite: str,
    plan: dict[str, Any],
    binding: dict[str, Any],
    compilation_key: dict[str, Any],
    evidence_path: Path | None,
    force_full: bool = False,
) -> tuple[str, str]:
    """Decide one suite's effective pipeline execution (HDB-141).

    Returns ``(decision, reason)`` where decision is one of the
    ``GATE_*`` tokens. Fail-safe order, evaluated top to bottom:

    1. ``force_full`` always runs the full suite.
    2. A broad plan (unknown, shared-contract, config, provider
       failure or no files) runs the full suite.
    3. A non-pilot target runs the full suite: effective omission
       is accredited for the CLI edit pilot only.
    4. Anything the enforce gate refuses (evidence absent,
       unreadable, legacy/unsupported, verdict not PASS, compilation
       or binding mismatch, or a required suite not positively
       covered) runs the full suite with the refusal as reason.
    5. Authorized pilot: selected suites execute (``workspace-tests``
       as the pilot subset), unselected suites omit as justified by
       the bound evidence, double-checked against the per-suite
       ``ExecutionDecision`` from :func:`assess_acceptance`.
    """
    if force_full:
        return GATE_RUN_FULL, "forced-full-suite"
    if suite not in SUITE_COMMANDS:
        return GATE_RUN_FULL, f"gate-unknown-suite:{suite}"
    broad_triggers = plan.get("broadTriggers") or []
    if plan.get("mode") == "broad" or broad_triggers:
        detail = ",".join(broad_triggers) or "broad-plan"
        return GATE_RUN_FULL, f"broad-coverage:{detail}"
    selected = list(plan.get("selectedSuites") or [])
    if PILOT_SUITE not in selected:
        return GATE_RUN_FULL, f"non-pilot-selection:{plan.get('mode', 'unknown')}"
    required_suites = _suite_order(set(PIPELINE_SUITES) | set(selected))
    refusal = enforce_refusal(evidence_path, compilation_key, binding, required_suites)
    if refusal is not None:
        return GATE_RUN_FULL, f"uncertainty:{refusal}"
    # Defense in depth (HDB-140): an omitted suite must also carry an
    # omit ExecutionDecision in the acceptance assessment, derived
    # from its observed result -- never from the stored verdict alone.
    try:
        evidence = load_json_file(evidence_path)  # type: ignore[arg-type]
    except (OSError, json.JSONDecodeError) as error:
        return GATE_RUN_FULL, f"uncertainty:shadow-evidence-unreadable:{error}"
    assessment = assess_acceptance(evidence, binding, compilation_key, required_suites)
    decisions = {row["suite"]: row["decision"] for row in assessment["decisions"]}
    if suite == PILOT_SUITE:
        return GATE_RUN_PILOT_SUBSET, "pilot-accredited:selected-pilot"
    if suite == "workspace-tests":
        return GATE_RUN_PILOT_SUBSET, "pilot-accredited:narrowed-to-pilot"
    if suite in selected:
        return GATE_RUN_SELECTED, "pilot-accredited:selected"
    if decisions.get(suite) != ExecutionDecision.OMIT.value:
        return GATE_RUN_FULL, f"uncertainty:suite-decision-not-omit:{suite}"
    return GATE_OMIT_JUSTIFIED, "pilot-accredited:evidence-covered"


def force_full_requested(flag: bool = False) -> bool:
    """True when --force-full or $HDB141_FORCE_FULL forces every suite."""
    if flag:
        return True
    return os.environ.get(FORCE_FULL_ENV, "").strip().lower() in FORCE_FULL_VALUES


def gate_evidence_path(explicit: Path | None) -> Path | None:
    """Resolve the shadow-evidence path for the gate (HDB-141).

    Precedence: explicit flag, then $HDB141_SHADOW_EVIDENCE, then the
    default target file when present. A flag/env path is returned
    even when missing so the refusal names it unreadable; the absent
    default resolves to None (no evidence presented).
    """
    env_value = os.environ.get(SHADOW_EVIDENCE_ENV, "").strip()
    if explicit is not None:
        return explicit
    if env_value:
        return Path(env_value)
    return DEFAULT_GATE_EVIDENCE if DEFAULT_GATE_EVIDENCE.is_file() else None


def stored_key_from(path: Path | None) -> dict[str, Any] | None:
    candidate = path or DEFAULT_STORED_KEY
    if not candidate.is_file():
        return None
    try:
        data = load_json_file(candidate)
    except (OSError, json.JSONDecodeError):
        return None
    return data.get("cacheKey", data) if isinstance(data, dict) else None


def cmd_plan(args: argparse.Namespace) -> int:
    base_ref = (
        args.base
        or os.environ.get("HDB131_BASE", "").strip()
        or None
    )
    resolution = resolve_changed_files(
        args.files or [],
        repo=args.repo,
        base_ref=base_ref,
        provider=args.provider,
    )
    plan = build_plan(resolution["files"], resolution["broadTriggers"])
    compilation_key = current_compilation_key(
        profile=args.profile, features=args.features
    )
    current_key = current_cache_key(
        profile=args.profile, features=args.features
    )
    cache = assess_cache(stored_key_from(args.stored_key), current_key)
    repo = args.repo or REPO_ROOT
    base_revision, candidate_revision = resolve_revisions(
        repo,
        resolution["providers"],
        base_ref=base_ref,
        base_revision=getattr(args, "base_revision", "") or None,
        candidate_revision=getattr(args, "candidate_revision", "") or None,
    )
    binding = build_binding(
        base=base_revision,
        candidate=candidate_revision,
        changed_files=resolution["files"],
        selected_suites=plan["selectedSuites"],
        effective_env=compilation_key["effectiveEnvironment"],
        repo=repo,
    )
    mode = "enforce" if args.enforce else "shadow"
    if args.enforce:
        required_suites = _suite_order(
            set(PIPELINE_SUITES) | set(plan["selectedSuites"])
        )
        refusal = enforce_refusal(
            args.shadow_evidence,
            compilation_key,
            binding,
            required_suites,
        )
        if refusal is not None:
            print(f"ENFORCE-REFUSED {refusal}")
            return 3
        print(
            "ENFORCE-OK acceptance evidence PASS bound to base, "
            "candidate, changes and selection"
        )
    if args.json:
        payload = {
            "plan": plan,
            "cache": cache,
            "cacheKey": current_key,
            "compilationKey": compilation_key,
            "binding": binding,
            "mode": mode,
            "providers": resolution["providers"],
            "repo": resolution["repo"],
            "providerMode": resolution["providerMode"],
        }
        print(json.dumps(payload, indent=2))
    else:
        print(
            render_plan_text(
                plan, cache, mode, resolution["providers"], binding
            )
        )
        print(f"CACHE-KEY {json.dumps(current_key, sort_keys=True)}")
    return 0


def cmd_gate(args: argparse.Namespace) -> int:
    """Print exactly one gate decision line for a pipeline suite (HDB-141).

    Default output is one line the pipeline shell guards branch on:
    ``HDB141-GATE suite=<suite> decision=<token> reason=<reason>``.
    The command always exits 0 once a decision line is printed --
    uncertainty widens to ``run-full``, it never fails the stage.
    Internal errors widen the same way and are reported on stderr.
    """
    suite = str(getattr(args, "suite", ""))
    try:
        base_ref = (
            getattr(args, "base", "")
            or os.environ.get("HDB131_BASE", "").strip()
            or None
        )
        resolution = resolve_changed_files(
            getattr(args, "files", []) or [],
            repo=args.repo,
            base_ref=base_ref,
            provider=getattr(args, "provider", "auto"),
        )
        plan = build_plan(resolution["files"], resolution["broadTriggers"])
        compilation_key = current_compilation_key(
            profile=args.profile, features=args.features
        )
        repo = args.repo or REPO_ROOT
        base_revision, candidate_revision = resolve_revisions(
            repo,
            resolution["providers"],
            base_ref=base_ref,
            base_revision=getattr(args, "base_revision", "") or None,
            candidate_revision=getattr(args, "candidate_revision", "") or None,
        )
        binding = build_binding(
            base=base_revision,
            candidate=candidate_revision,
            changed_files=resolution["files"],
            selected_suites=plan["selectedSuites"],
            effective_env=compilation_key["effectiveEnvironment"],
            repo=repo,
        )
        decision, reason = decide_gate(
            suite,
            plan,
            binding,
            compilation_key,
            gate_evidence_path(getattr(args, "shadow_evidence", None)),
            force_full=force_full_requested(bool(getattr(args, "force_full", False))),
        )
    except Exception as error:  # fail safe: widen to full coverage
        print(
            f"HDB141-GATE-ERROR {type(error).__name__}: {error}",
            file=sys.stderr,
        )
        decision, reason = GATE_RUN_FULL, f"gate-error:{type(error).__name__}"
        plan, binding = {}, {}
    if getattr(args, "json", False):
        print(
            json.dumps(
                {
                    "suite": suite,
                    "decision": decision,
                    "reason": reason,
                    "plan": plan,
                    "binding": binding,
                },
                indent=2,
            )
        )
    else:
        print(f"HDB141-GATE suite={suite} decision={decision} reason={reason}")
    return 0


def cmd_check_cache(args: argparse.Namespace) -> int:
    current_key = current_cache_key(
        profile=args.profile, features=args.features
    )
    stored = stored_key_from(args.stored_key)
    if args.stored_key_json:
        stored = json.loads(args.stored_key_json)
    cache = assess_cache(stored, current_key)
    if cache["compatible"]:
        print("CACHE-COMPATIBLE reuse allowed on all axes")
        return 0
    axes = ",".join(cache["mismatchedAxes"])
    print(f"CACHE-REJECT axes={axes} reason={cache['reason']}")
    return 2


def _load_optional_commands(path: Path | None) -> dict[str, str] | None:
    if path is None:
        return None
    data = load_json_file(path)
    if not isinstance(data, dict):
        raise ValueError(f"commands file must contain a JSON object: {path}")
    return {str(suite): str(command) for suite, command in data.items()}


def cmd_shadow_compare(args: argparse.Namespace) -> int:
    candidate_results = load_json_file(
        args.candidate_results or args.selected_results
    )
    base_results = load_json_file(args.base_results or args.full_results)
    selected_suites = args.selected_suites or sorted(candidate_results.keys())
    if isinstance(selected_suites, str):
        selected_suites = [
            suite.strip() for suite in selected_suites.split(",") if suite.strip()
        ]
    candidate_commands = _load_optional_commands(args.candidate_commands)
    base_commands = _load_optional_commands(args.base_commands)
    compilation_key = current_compilation_key(
        profile=args.profile, features=args.features
    )
    environment = compilation_key["effectiveEnvironment"]
    repo = args.repo or REPO_ROOT
    base_ref = (
        getattr(args, "base", "")
        or os.environ.get("HDB131_BASE", "").strip()
        or None
    )
    if args.files:
        changed_files: list[str] = []
        for item in args.files:
            changed_files.extend(
                part.strip() for part in item.split(",") if part.strip()
            )
        providers: list[dict[str, Any]] = [
            _provider_result("explicit", "ok", files=changed_files)
        ]
    else:
        resolution = resolve_changed_files(
            [], repo=repo, base_ref=base_ref, provider=args.provider
        )
        changed_files = resolution["files"]
        providers = resolution["providers"]
    base_revision, candidate_revision = resolve_revisions(
        repo,
        providers,
        base_ref=base_ref,
        base_revision=getattr(args, "base_revision", "") or None,
        candidate_revision=getattr(args, "candidate_revision", "") or None,
    )
    binding = build_binding(
        base=base_revision,
        candidate=candidate_revision,
        changed_files=changed_files,
        selected_suites=selected_suites,
        effective_env=environment,
        repo=repo,
    )
    evidence = build_acceptance_evidence(
        binding,
        compilation_key,
        candidate_results,
        base_results,
        selected_suites,
        candidate_commands,
        base_commands,
        environment,
        environment,
    )
    comparison = evidence["comparison"]
    if args.out:
        args.out.write_text(
            json.dumps(evidence, indent=2) + "\n", encoding="utf-8"
        )
    print(f"SHADOW verdict={comparison['verdict']}")
    print(f"SHADOW unjustifiedOmissions={comparison['unjustifiedOmissions']}")
    print(f"SHADOW selectedDisagreements={comparison['selectedDisagreements']}")
    print(f"SHADOW missingSelectedSuites={evidence['missingSelectedSuites']}")
    print(f"SHADOW notRunSuites={evidence['notRunSuites']}")
    print(f"SHADOW sameEnvironment={comparison['sameEnvironment']}")
    return 0 if comparison["verdict"] == "PASS" else 4


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    plan_parser = sub.add_parser("plan", help="explain the impact selection")
    plan_parser.add_argument("--files", action="append", default=[])
    plan_parser.add_argument(
        "--repo",
        type=Path,
        default=None,
        help="repository or worktree to inspect (default: this script's repo root)",
    )
    plan_parser.add_argument(
        "--base",
        default="",
        help="base ref for the committed providers (merge-base); "
        "falls back to $HDB131_BASE, then to local candidate refs",
    )
    plan_parser.add_argument(
        "--provider",
        choices=list(PROVIDER_MODES),
        default="auto",
        help="change providers: auto/agent = branch commits since "
        "merge-base plus local work; pr = PR-head commits since "
        "merge-base plus local work; local = uncommitted work only",
    )
    plan_parser.add_argument(
        "--base-revision",
        default="",
        help="exact base revision the acceptance binding is checked "
        "against (default: provider merge-base or --base ref)",
    )
    plan_parser.add_argument(
        "--candidate-revision",
        default="",
        help="exact candidate revision the acceptance binding is "
        "checked against (default: HEAD of --repo)",
    )
    plan_parser.add_argument("--shadow", action="store_true", default=True)
    plan_parser.add_argument("--enforce", action="store_true")
    plan_parser.add_argument("--shadow-evidence", type=Path, default=None)
    plan_parser.add_argument("--stored-key", type=Path, default=None)
    plan_parser.add_argument("--profile", default="debug")
    plan_parser.add_argument("--features", default="")
    plan_parser.add_argument("--json", action="store_true")
    plan_parser.set_defaults(func=cmd_plan)

    gate_parser = sub.add_parser(
        "gate",
        help="effective per-suite decision for pipeline.kts (HDB-141)",
    )
    gate_parser.add_argument("--suite", required=True)
    gate_parser.add_argument("--files", action="append", default=[])
    gate_parser.add_argument("--repo", type=Path, default=None)
    gate_parser.add_argument("--base", default="")
    gate_parser.add_argument(
        "--provider", choices=list(PROVIDER_MODES), default="auto"
    )
    gate_parser.add_argument("--base-revision", default="")
    gate_parser.add_argument("--candidate-revision", default="")
    gate_parser.add_argument("--shadow-evidence", type=Path, default=None)
    gate_parser.add_argument("--force-full", action="store_true")
    gate_parser.add_argument("--profile", default="debug")
    gate_parser.add_argument("--features", default="")
    gate_parser.add_argument("--json", action="store_true")
    gate_parser.set_defaults(func=cmd_gate)

    cache_parser = sub.add_parser("check-cache", help="assess cache reuse")
    cache_parser.add_argument("--stored-key", type=Path, default=None)
    cache_parser.add_argument("--stored-key-json", default="")
    cache_parser.add_argument("--profile", default="debug")
    cache_parser.add_argument("--features", default="")
    cache_parser.set_defaults(func=cmd_check_cache)

    shadow_parser = sub.add_parser(
        "shadow-compare", help="compare selected vs full conclusions"
    )
    shadow_parser.add_argument("--selected-results", type=Path, required=True)
    shadow_parser.add_argument("--full-results", type=Path, required=True)
    shadow_parser.add_argument(
        "--candidate-results",
        type=Path,
        default=None,
        help="candidate run results (overrides --selected-results)",
    )
    shadow_parser.add_argument(
        "--base-results",
        type=Path,
        default=None,
        help="base run results (overrides --full-results)",
    )
    shadow_parser.add_argument(
        "--candidate-commands",
        type=Path,
        default=None,
        help="JSON object suite -> command for the candidate run",
    )
    shadow_parser.add_argument(
        "--base-commands",
        type=Path,
        default=None,
        help="JSON object suite -> command for the base run",
    )
    shadow_parser.add_argument(
        "--repo",
        type=Path,
        default=None,
        help="repository or worktree the binding is taken from "
        "(default: this script's repo root)",
    )
    shadow_parser.add_argument("--files", action="append", default=[])
    shadow_parser.add_argument("--base", default="")
    shadow_parser.add_argument(
        "--provider", choices=list(PROVIDER_MODES), default="auto"
    )
    shadow_parser.add_argument("--base-revision", default="")
    shadow_parser.add_argument("--candidate-revision", default="")
    shadow_parser.add_argument("--selected-suites", default="")
    shadow_parser.add_argument("--out", type=Path, default=None)
    shadow_parser.add_argument("--profile", default="debug")
    shadow_parser.add_argument("--features", default="")
    shadow_parser.set_defaults(func=cmd_shadow_compare)
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    return int(args.func(args))


if __name__ == "__main__":
    sys.exit(main())
