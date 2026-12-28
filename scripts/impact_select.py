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
  shadow evidence file with verdict PASS and a matching cache key is
  presented. The default pipeline mode is shadow (advisory): every
  stage still runs, so nothing is ever omitted without that proof.

The CLI edit journey (``task_edit_command.rs`` and its tests) is the
pilot: it narrows to the compat oracle (whose create-view-edit
scenario exercises task edit) plus the pilot edit test binaries, each
with a traceable reason. ``cli.rs`` is deliberately not pilot scope
while it remains the CLI aggregator (sync, hooks, worktree, daemon,
...): any change there widens to broad coverage instead of being
misclassified as an edit.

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
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_STORED_KEY = REPO_ROOT / "target" / ".hdb126-cache-key.json"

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
    "cargo test --offline -p hodei-boards "
    "--test task_edit_command --test task_content_edit --test cli"
)

SUITE_COMMANDS = {
    "compat": "python3 compat/runner/run_compat.py self-test",
    "contracts": "cargo test --offline --quiet -p hodei-boards-core compat",
    "workspace-tests": "cargo test --offline --workspace",
    PILOT_SUITE: PILOT_COMMAND,
    "release-build": "cargo build --offline --release",
    "binary-identity": "release binary --version and --help",
    "ops-chart": "helm lint deploy/helm/hodei-boards",
    "ops-image": "podman build -f deploy/oci/Dockerfile.runtime",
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
                    else f"cargo test --offline -p {crate_name.split('::')[0]} "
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


def current_cache_key(
    profile: str = "debug",
    features: str = "",
    lockfile: Path | None = None,
    toolchain: str | None = None,
) -> dict[str, str]:
    """Build the compatibility key for reusing a previous compilation."""
    lockfile = lockfile or REPO_ROOT / "Cargo.lock"
    try:
        digest = lockfile_digest(lockfile)
    except OSError:
        digest = "missing"
    normalized_features = ",".join(
        sorted(part.strip() for part in features.split(",") if part.strip())
    )
    return {
        "toolchain": toolchain if toolchain is not None else current_toolchain(),
        "profile": profile,
        "features": normalized_features,
        "lockfile": digest,
    }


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


def compare_shadow(
    selected_results: dict[str, str],
    full_results: dict[str, str],
    selected_suites: list[str],
) -> dict[str, Any]:
    """Compare selected conclusions against the full suite (shadow mode)."""
    unjustified_omissions = sorted(
        suite
        for suite, conclusion in full_results.items()
        if conclusion == "fail" and suite not in selected_results
    )
    disagreements = sorted(
        suite
        for suite in selected_suites
        if suite in selected_results
        and suite in full_results
        and selected_results[suite] != full_results[suite]
    )
    verdict = (
        "PASS"
        if not unjustified_omissions and not disagreements
        else "FAIL"
    )
    return {
        "verdict": verdict,
        "selectedSuites": selected_suites,
        "selectedResults": selected_results,
        "fullResults": full_results,
        "unjustifiedOmissions": unjustified_omissions,
        "selectedDisagreements": disagreements,
    }


def render_plan_text(
    plan: dict[str, Any],
    cache: dict[str, Any],
    mode: str,
    providers: list[dict[str, Any]] | None = None,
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
    if mode == "shadow":
        lines.append(
            "NOTE shadow mode: the pipeline still runs every stage; "
            "this plan is advisory until shadow evidence authorizes omission"
        )
    return "\n".join(lines)


def enforce_refusal(
    evidence_path: Path | None, current_key: dict[str, str]
) -> str | None:
    """Return a refusal reason unless shadow evidence authorizes omission."""
    if evidence_path is None:
        return "no-shadow-evidence-presented"
    try:
        evidence = load_json_file(evidence_path)
    except (OSError, json.JSONDecodeError) as error:
        return f"shadow-evidence-unreadable:{error}"
    if evidence.get("verdict") != "PASS":
        return "shadow-evidence-not-pass"
    stored_key = evidence.get("cacheKey") or {}
    mismatched = [
        axis for axis in CACHE_AXES if str(stored_key.get(axis, "")) != current_key[axis]
    ]
    if mismatched:
        return "shadow-evidence-key-mismatch:" + ",".join(mismatched)
    return None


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
    current_key = current_cache_key(
        profile=args.profile, features=args.features
    )
    cache = assess_cache(stored_key_from(args.stored_key), current_key)
    mode = "enforce" if args.enforce else "shadow"
    if args.enforce:
        refusal = enforce_refusal(args.shadow_evidence, current_key)
        if refusal is not None:
            print(f"ENFORCE-REFUSED {refusal}")
            return 3
        print("ENFORCE-OK shadow evidence PASS with matching cache key")
    if args.json:
        payload = {
            "plan": plan,
            "cache": cache,
            "cacheKey": current_key,
            "mode": mode,
            "providers": resolution["providers"],
            "repo": resolution["repo"],
            "providerMode": resolution["providerMode"],
        }
        print(json.dumps(payload, indent=2))
    else:
        print(render_plan_text(plan, cache, mode, resolution["providers"]))
        print(f"CACHE-KEY {json.dumps(current_key, sort_keys=True)}")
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


def cmd_shadow_compare(args: argparse.Namespace) -> int:
    selected_results = load_json_file(args.selected_results)
    full_results = load_json_file(args.full_results)
    selected_suites = args.selected_suites or sorted(selected_results.keys())
    if isinstance(selected_suites, str):
        selected_suites = [s.strip() for s in selected_suites.split(",")]
    comparison = compare_shadow(selected_results, full_results, selected_suites)
    current_key = current_cache_key(
        profile=args.profile, features=args.features
    )
    evidence = {"cacheKey": current_key, **comparison}
    if args.out:
        args.out.write_text(
            json.dumps(evidence, indent=2) + "\n", encoding="utf-8"
        )
    print(f"SHADOW verdict={comparison['verdict']}")
    print(f"SHADOW unjustifiedOmissions={comparison['unjustifiedOmissions']}")
    print(f"SHADOW selectedDisagreements={comparison['selectedDisagreements']}")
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
    plan_parser.add_argument("--shadow", action="store_true", default=True)
    plan_parser.add_argument("--enforce", action="store_true")
    plan_parser.add_argument("--shadow-evidence", type=Path, default=None)
    plan_parser.add_argument("--stored-key", type=Path, default=None)
    plan_parser.add_argument("--profile", default="debug")
    plan_parser.add_argument("--features", default="")
    plan_parser.add_argument("--json", action="store_true")
    plan_parser.set_defaults(func=cmd_plan)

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
