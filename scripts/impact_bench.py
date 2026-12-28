#!/usr/bin/env python3
"""Equivalence bench for impact-selected vs full gate runs (HDB-126).

Runs one variant N times (default 5, the acceptance minimum) on the
same tree state and records, per run: wall time (perf_counter),
child CPU time (user+sys delta of RUSAGE_CHILDREN, so cargo/rustc/test
processes are counted), exit code, and whether the run reused the
existing compilation (cargo emitted no ``Compiling hodei-boards``
line). The aggregate reports the median wall and CPU time and the
compilation reuse rate per variant.

Variants:
- ``selected``: the pilot command for a CLI edit change
  (task_edit_command + task_content_edit + cli test binaries).
- ``full``: the pipeline ``workspace-tests`` stage command
  (``cargo test --offline --workspace``).
- ``cold``: the selected command after ``cargo clean -p hodei-boards``
  before every run, i.e. the no-reuse baseline that shows what a
  rejected cache key costs.

Results are appended as JSON lines to ``--out`` so runs can be split
across invocations; ``--aggregate`` prints the per-variant summary
from such a file. Nothing is downloaded (``--offline`` throughout).

Measurement hygiene (HDB-126): this machine's global Cargo config
points every checkout at one shared target directory behind sccache,
and parallel worktrees build there too, so cargo re-emits
``Compiling`` lines even when artifacts are effectively reused. To
measure compilation reuse honestly the bench builds in an isolated
``CARGO_TARGET_DIR`` (a fresh temp directory unless ``--target-dir``
is given) with the rustc wrapper disabled. The first run of the
first variant pays the cold dependency build; later runs measure
the warm steady state the pipeline sees between changes. Keep
``--out`` outside the checkout too: the build script watches the
tree root for dirty detection, so bench writes between runs would
force recompiles by design, not by reuse failure.

Worktree reuse profiles (HDB-147)
---------------------------------
On top of the HDB-126 variants, ``--profile`` compares how several
equivalent worktrees reuse compilation without touching the global
Cargo configuration or the machine-shared target directory:

- ``isolated``: one bench-owned ``CARGO_TARGET_DIR`` per invocation
  (the HDB-126 behaviour above).
- ``shared``: one explicit bench-owned directory
  (``--shared-target-dir``) shared by every run/worktree of the
  comparison. It is never the configured global target.
- ``cache-compatible``: artifacts live under a subdirectory named by
  the compatibility fingerprint, so a run whose key differs can
  never reuse artifacts built under another key.
- ``absent``: a fresh directory per run, removed after measuring;
  the record declares ``cacheAbsent=True`` (no sccache either: the
  wrapper stays disabled, so sccache hits are ``NOT_RUN`` here).

Every record carries the compatibility key (toolchain, target,
flags, features, lockfile digest -- see :func:`compatibility_key`),
wall and CPU time, the entry lock wait plus cargo's own
``Blocking waiting for file lock`` lines, the target-directory disk
bytes before/after, and the real compilation-reuse signal (cargo
``Compiling`` lines). :func:`assess_compatibility` is the testable
invalidation rule: any axis mismatch rejects reuse.
:func:`select_profile` picks a profile only when it beats the
incumbent with identical exit codes and compatibility fingerprint.
:func:`build_comparison` attaches command and results per
profile/variant under one environment and lists the profiles with
no records as ``NOT_RUN`` instead of inventing rows.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import resource
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

try:
    import fcntl
except ImportError:  # pragma: no cover - bench runs on Linux
    fcntl = None  # type: ignore[assignment]

REPO_ROOT = Path(__file__).resolve().parents[1]

SELECTED_COMMAND = (
    "cargo test --offline -p hodei-boards "
    "--test task_edit_command --test task_content_edit --test cli"
)
FULL_COMMAND = "cargo test --offline --workspace"
COLD_CLEAN_COMMAND = "cargo clean -p hodei-boards"

VARIANTS = {
    "selected": (SELECTED_COMMAND, False),
    "full": (FULL_COMMAND, False),
    "cold": (SELECTED_COMMAND, True),
}

# HDB-147 reuse profiles, in comparison order.
PROFILES = ("isolated", "shared", "cache-compatible", "absent")

# Compatibility axes (HDB-147 AC2): any mismatch invalidates reuse.
COMPAT_AXES = ("toolchain", "target", "flags", "features", "lockfile")
COMPAT_KEY_FILENAME = ".hdb147-compat-key.json"
LOCK_WAIT_TIMEOUT_S = 120.0


def child_cpu_seconds() -> float:
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def bench_env(
    target_dir: Path, target_triple: str | None = None
) -> dict[str, str]:
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(target_dir)
    env["CARGO_BUILD_RUSTC_WRAPPER"] = ""
    if target_triple:
        env["CARGO_BUILD_TARGET"] = target_triple
    return env


def normalize_features(features: str) -> str:
    return ",".join(
        sorted(part.strip() for part in features.split(",") if part.strip())
    )


def normalize_flags(flags: str) -> str:
    return " ".join(flags.split())


def lockfile_digest_value(lockfile: Path) -> str:
    try:
        return hashlib.sha256(lockfile.read_bytes()).hexdigest()
    except OSError:
        return "missing"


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
        return first.strip() or "unknown"
    except (OSError, subprocess.TimeoutExpired):
        return "unknown"


def compatibility_key(
    toolchain: str | None = None,
    target: str | None = None,
    flags: str | None = None,
    features: str = "",
    lockfile: Path | None = None,
    lockfile_digest: str | None = None,
) -> dict[str, str]:
    """Compatibility key for reuse decisions (HDB-147 AC2).

    Axes: toolchain, target (``CARGO_BUILD_TARGET`` or ``host``),
    flags (``RUSTFLAGS``, whitespace-normalized), features
    (sorted) and lockfile (sha256 digest or ``missing``).
    """
    return {
        "toolchain": (
            toolchain if toolchain is not None else current_toolchain()
        ),
        "target": target
        if target is not None
        else (os.environ.get("CARGO_BUILD_TARGET") or "host"),
        "flags": normalize_flags(
            flags if flags is not None else os.environ.get("RUSTFLAGS", "")
        ),
        "features": normalize_features(features),
        "lockfile": lockfile_digest
        if lockfile_digest is not None
        else lockfile_digest_value(lockfile or REPO_ROOT / "Cargo.lock"),
    }


def compatibility_fingerprint(key: dict[str, str]) -> str:
    canonical = json.dumps(key, sort_keys=True, ensure_ascii=False)
    return hashlib.sha256(canonical.encode("utf-8")).hexdigest()


def assess_compatibility(
    stored: dict[str, str] | None, current: dict[str, str]
) -> dict:
    """Reject reuse when any compatibility axis differs (AC2 rule)."""
    if stored is None:
        return {
            "compatible": False,
            "mismatchedAxes": list(COMPAT_AXES),
            "action": "reject-reuse",
            "reason": "no-stored-compat-key",
        }
    mismatched = [
        axis
        for axis in COMPAT_AXES
        if str(stored.get(axis, "")) != str(current.get(axis, ""))
    ]
    return {
        "compatible": not mismatched,
        "mismatchedAxes": mismatched,
        "action": "reuse" if not mismatched else "reject-reuse",
        "reason": "key-match" if not mismatched else "key-mismatch",
    }


def load_stored_key(base_dir: Path) -> dict[str, str] | None:
    path = base_dir / COMPAT_KEY_FILENAME
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    key = data.get("compatibilityKey") if isinstance(data, dict) else None
    return key if isinstance(key, dict) else None


def save_stored_key(base_dir: Path, key: dict[str, str]) -> None:
    base_dir.mkdir(parents=True, exist_ok=True)
    payload = {
        "compatibilityKey": key,
        "compatibilityFingerprint": compatibility_fingerprint(key),
    }
    (base_dir / COMPAT_KEY_FILENAME).write_text(
        json.dumps(payload, indent=2) + "\n", encoding="utf-8"
    )


def resolve_target_dir(
    profile: str,
    base_dir: Path,
    key: dict[str, str],
    stored: dict[str, str] | None,
) -> Path:
    """Effective target directory for one run under ``profile``.

    ``cache-compatible`` always namespaces by fingerprint, so an
    incompatible key can never land on another key's artifacts.
    ``shared`` reuses the explicit bench-owned directory only when
    the stored key matches (or none is stored yet); a mismatch
    falls back to the fingerprint namespace instead of reusing
    incompatible artifacts. ``isolated`` keeps the HDB-126 meaning.
    ``absent`` is resolved by the caller (fresh dir per run).
    """
    fingerprint = compatibility_fingerprint(key)[:16]
    if profile == "cache-compatible":
        return base_dir / fingerprint
    if profile == "shared":
        if stored is not None and not assess_compatibility(stored, key)[
            "compatible"
        ]:
            return base_dir / fingerprint
        return base_dir
    return base_dir


def disk_bytes(path: Path) -> int:
    """Total file bytes under ``path`` (0 when it does not exist)."""
    total = 0
    for root, _dirs, files in os.walk(path):
        for name in files:
            try:
                total += os.lstat(Path(root) / name).st_size
            except OSError:
                continue
    return total


def measure_lock_wait(
    target_dir: Path, timeout_s: float = LOCK_WAIT_TIMEOUT_S
) -> tuple[float, bool]:
    """Seconds spent waiting for the cargo build lock at entry.

    Polls an exclusive flock on ``<target>/.cargo-lock`` before
    cargo starts; returns ``(waited_s, contended)``. Cargo's own
    ``Blocking waiting for file lock`` lines are counted in the
    record as the complementary signal. When the wait exceeds
    ``timeout_s`` the measured value is the full timeout and the
    run proceeds anyway (cargo reports its own blocking).
    """
    if fcntl is None:  # pragma: no cover - non-POSIX fallback
        return 0.0, False
    target_dir.mkdir(parents=True, exist_ok=True)
    lock_path = target_dir / ".cargo-lock"
    fd = os.open(str(lock_path), os.O_CREAT | os.O_RDWR)
    started = time.perf_counter()
    contended = False
    acquired = False
    try:
        while True:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                acquired = True
                break
            except BlockingIOError:
                contended = True
                if time.perf_counter() - started >= timeout_s:
                    break
                time.sleep(0.01)
        waited = time.perf_counter() - started
        if acquired:
            fcntl.flock(fd, fcntl.LOCK_UN)
    finally:
        os.close(fd)
    return round(waited, 3), contended


def select_profile(
    summaries: dict[str, dict], incumbent: str = "isolated"
) -> dict:
    """Pick a faster reuse profile without altering results (AC2).

    ``summaries`` maps profile name to a summary carrying
    ``medianWallS``, ``exitCodes``, ``runs`` and
    ``compatibilityFingerprint``. A challenger is selectable only
    when the incumbent ran, every compared profile exited 0 under
    one identical compatibility fingerprint, and the challenger's
    median wall is strictly below the incumbent's.
    """
    considered = {
        name: {
            "runs": data.get("runs", 0),
            "medianWallS": data.get("medianWallS"),
            "exitCodes": data.get("exitCodes", []),
            "compatibilityFingerprint": data.get(
                "compatibilityFingerprint"
            ),
        }
        for name, data in summaries.items()
    }
    base = summaries.get(incumbent)
    if not base or not base.get("runs"):
        return {
            "selected": None,
            "incumbent": incumbent,
            "reason": "incumbent-not-run",
            "considered": considered,
        }
    fingerprints = {
        data.get("compatibilityFingerprint") for data in summaries.values()
        if data.get("runs")
    }
    if len(fingerprints) != 1 or None in fingerprints:
        return {
            "selected": None,
            "incumbent": incumbent,
            "reason": "environment-mismatch",
            "considered": considered,
        }
    if any(
        data.get("exitCodes") != [0]
        for data in summaries.values()
        if data.get("runs")
    ):
        return {
            "selected": None,
            "incumbent": incumbent,
            "reason": "exit-codes-differ",
            "considered": considered,
        }
    best_name: str | None = None
    best_wall: float | None = None
    for name, data in summaries.items():
        if name == incumbent or not data.get("runs"):
            continue
        wall = data.get("medianWallS")
        if wall is None:
            continue
        if best_wall is None or wall < best_wall:
            best_name, best_wall = name, wall
    if best_name is None:
        return {
            "selected": None,
            "incumbent": incumbent,
            "reason": "no-challenger-run",
            "considered": considered,
        }
    if best_wall >= base["medianWallS"]:
        return {
            "selected": None,
            "incumbent": incumbent,
            "reason": "no-improvement-over-incumbent",
            "considered": considered,
        }
    return {
        "selected": best_name,
        "incumbent": incumbent,
        "reason": "faster-with-identical-results",
        "considered": considered,
    }


def run_once(
    variant: str,
    command: str,
    cold: bool,
    run_index: int,
    target_dir: Path,
    worktree: Path | None = None,
    profile: str = "isolated",
    compat_key: dict[str, str] | None = None,
    assessment: dict | None = None,
) -> dict:
    """Run once and record wall, CPU, lock wait, disk and hits.

    Positional signature is unchanged from HDB-126 (the HDB-141
    pair bench calls it positionally); HDB-147 fields are keyword
    only. ``cacheAbsent`` is declared for the ``absent`` profile:
    no shared directory and no sccache (wrapper disabled), so
    sccache ``cacheHits`` stays ``NOT_RUN`` rather than invented.
    """
    cwd = worktree or REPO_ROOT
    key = compat_key or compatibility_key(lockfile=cwd / "Cargo.lock")
    target_triple = key.get("target")
    env = bench_env(
        target_dir,
        target_triple if target_triple not in (None, "host") else None,
    )
    if cold:
        cleaned = subprocess.run(
            COLD_CLEAN_COMMAND,
            shell=True,
            cwd=cwd,
            capture_output=True,
            text=True,
            check=False,
            env=env,
        )
        if cleaned.returncode != 0:
            raise RuntimeError(
                f"cargo clean failed ({cleaned.returncode}): "
                f"{cleaned.stderr.strip()[:200]}"
            )
    lock_wait_s, lock_contended = measure_lock_wait(target_dir)
    disk_before = disk_bytes(target_dir)
    cpu_before = child_cpu_seconds()
    started = time.perf_counter()
    completed = subprocess.run(
        command,
        shell=True,
        cwd=cwd,
        capture_output=True,
        text=True,
        check=False,
        env=env,
    )
    wall = time.perf_counter() - started
    cpu = child_cpu_seconds() - cpu_before
    output_lines = (completed.stderr + completed.stdout).splitlines()
    compiling = sum(
        1
        for line in output_lines
        if line.strip().startswith("Compiling hodei-boards ")
        or line.strip() == "Compiling hodei-boards"
    )
    compiling_total = sum(
        1 for line in output_lines if line.strip().startswith("Compiling ")
    )
    blocking_lines = sum(
        1
        for line in output_lines
        if "Blocking waiting for file lock" in line
    )
    disk_after = disk_bytes(target_dir)
    return {
        "variant": variant,
        "run": run_index,
        "command": command,
        "exitCode": completed.returncode,
        "wallS": round(wall, 3),
        "cpuS": round(cpu, 3),
        "lockWaitS": lock_wait_s,
        "lockContended": lock_contended,
        "lockBlockingLines": blocking_lines,
        "diskBeforeBytes": disk_before,
        "diskAfterBytes": disk_after,
        "diskDeltaBytes": disk_after - disk_before,
        "compilingHodeiBoards": compiling,
        "compilingTotal": compiling_total,
        "compilationHits": 1 if compiling == 0 else 0,
        "reusedCompilation": compiling == 0,
        "coldCleanBeforeRun": cold,
        "isolatedTargetDir": str(target_dir),
        "rustcWrapper": "",
        "profile": profile,
        "worktree": str(cwd),
        "cacheAbsent": profile == "absent",
        "cacheHits": None,
        "cacheHitsStatus": "NOT_RUN wrapper-disabled",
        "compatibilityKey": key,
        "compatibilityFingerprint": compatibility_fingerprint(key),
        "compatibilityAssessment": assessment
        or assess_compatibility(key, key),
    }


def _median_or_none(values: list) -> float | None:
    return round(statistics.median(values), 3) if values else None


def aggregate(records: list[dict]) -> dict[str, dict]:
    by_variant: dict[str, list[dict]] = {}
    for record in records:
        by_variant.setdefault(record["variant"], []).append(record)
    summary = {}
    for variant, runs in sorted(by_variant.items()):
        walls = [r["wallS"] for r in runs]
        cpus = [r["cpuS"] for r in runs]
        summary[variant] = {
            "runs": len(runs),
            "medianWallS": round(statistics.median(walls), 3),
            "medianCpuS": round(statistics.median(cpus), 3),
            "medianLockWaitS": _median_or_none(
                [r["lockWaitS"] for r in runs if "lockWaitS" in r]
            ),
            "medianDiskDeltaBytes": _median_or_none(
                [r["diskDeltaBytes"] for r in runs if "diskDeltaBytes" in r]
            ),
            "reuseRate": round(
                sum(1 for r in runs if r["reusedCompilation"]) / len(runs), 3
            ),
            "exitCodes": sorted({r["exitCode"] for r in runs}),
            "wallsS": walls,
            "cpusS": cpus,
        }
    return summary


def aggregate_by_profile(records: list[dict]) -> dict[str, dict]:
    """Per-profile summaries for :func:`select_profile` (HDB-147).

    A profile whose records mix several compatibility
    fingerprints (``--out`` accumulates invocations) aggregates
    to ``compatibilityFingerprint=None``: :func:`select_profile`
    then refuses any selection instead of trusting the last
    record's fingerprint, keeping it consistent with
    ``sameEnvironment`` in :func:`build_comparison`.
    """
    by_profile: dict[str, list[dict]] = {}
    for record in records:
        by_profile.setdefault(
            record.get("profile", "isolated"), []
        ).append(record)
    summary: dict[str, dict] = {}
    for profile, runs in sorted(by_profile.items()):
        fingerprints = {
            r.get("compatibilityFingerprint") for r in runs
        }
        fingerprint = (
            next(iter(fingerprints)) if len(fingerprints) == 1 else None
        )
        summary[profile] = {
            "runs": len(runs),
            "medianWallS": _median_or_none([r["wallS"] for r in runs]),
            "medianCpuS": _median_or_none([r["cpuS"] for r in runs]),
            "medianLockWaitS": _median_or_none(
                [r["lockWaitS"] for r in runs if "lockWaitS" in r]
            ),
            "medianDiskDeltaBytes": _median_or_none(
                [r["diskDeltaBytes"] for r in runs if "diskDeltaBytes" in r]
            ),
            "reuseRate": round(
                sum(1 for r in runs if r["reusedCompilation"]) / len(runs),
                3,
            ),
            "exitCodes": sorted({r["exitCode"] for r in runs}),
            "compatibilityFingerprint": fingerprint,
            "cacheAbsent": any(r.get("cacheAbsent") for r in runs),
            "commands": sorted({r["command"] for r in runs}),
        }
    return summary


def build_comparison(records: list[dict]) -> dict:
    """Candidate/base-style comparison rows per profile (AC3).

    Rows attach command and results per profile/variant; profiles
    present in :data:`PROFILES` with no records are listed under
    ``notRun`` instead of being invented. ``sameEnvironment`` is
    true only when every record carries one identical
    compatibility fingerprint.
    """
    groups: dict[tuple[str, str], list[dict]] = {}
    for record in records:
        key = (record.get("profile", "isolated"), record["variant"])
        groups.setdefault(key, []).append(record)
    rows = []
    for (profile, variant), runs in sorted(groups.items()):
        rows.append(
            {
                "profile": profile,
                "variant": variant,
                "command": runs[0]["command"],
                "commandKind": "cargo",
                "runs": len(runs),
                "medianWallS": _median_or_none([r["wallS"] for r in runs]),
                "medianCpuS": _median_or_none([r["cpuS"] for r in runs]),
                "medianLockWaitS": _median_or_none(
                    [r["lockWaitS"] for r in runs if "lockWaitS" in r]
                ),
                "medianDiskDeltaBytes": _median_or_none(
                    [r["diskDeltaBytes"] for r in runs if "diskDeltaBytes" in r]
                ),
                "reuseRate": round(
                    sum(1 for r in runs if r["reusedCompilation"])
                    / len(runs),
                    3,
                ),
                "exitCodes": sorted({r["exitCode"] for r in runs}),
                "compatibilityFingerprint": runs[-1].get(
                    "compatibilityFingerprint"
                ),
                "cacheAbsent": any(r.get("cacheAbsent") for r in runs),
                "status": "ran",
            }
        )
    fingerprints = {
        r.get("compatibilityFingerprint") for r in records if r.get(
            "compatibilityFingerprint"
        )
    }
    ran_profiles = {profile for profile, _variant in groups}
    not_run = [
        {"profile": profile, "status": "NOT_RUN", "reason": "no-records"}
        for profile in PROFILES
        if profile not in ran_profiles
    ]
    return {
        "rows": rows,
        "notRun": not_run,
        "sameEnvironment": len(fingerprints) == 1 and bool(records),
        "compatibilityFingerprints": sorted(
            fp for fp in fingerprints if fp
        ),
        "profileSelection": select_profile(aggregate_by_profile(records)),
    }


def print_summary(summary: dict[str, dict]) -> None:
    for variant, data in summary.items():
        print(
            f"variant={variant} runs={data['runs']} "
            f"median_wall_s={data['medianWallS']} "
            f"median_cpu_s={data['medianCpuS']} "
            f"reuse_rate={data['reuseRate']} "
            f"exit_codes={data['exitCodes']}"
        )


def print_comparison(comparison: dict) -> None:
    for row in comparison["rows"]:
        print(
            f"profile={row['profile']} variant={row['variant']} "
            f"runs={row['runs']} median_wall_s={row['medianWallS']} "
            f"median_cpu_s={row['medianCpuS']} "
            f"median_lock_wait_s={row['medianLockWaitS']} "
            f"median_disk_delta_bytes={row['medianDiskDeltaBytes']} "
            f"reuse_rate={row['reuseRate']} "
            f"exit_codes={row['exitCodes']} "
            f"cache_absent={row['cacheAbsent']} "
            f"fingerprint={row['compatibilityFingerprint']} "
            f"command={row['command']}"
        )
    for entry in comparison["notRun"]:
        print(
            f"profile={entry['profile']} status=NOT_RUN "
            f"reason={entry['reason']}"
        )
    selection = comparison["profileSelection"]
    print(
        f"same_environment={comparison['sameEnvironment']} "
        f"selected_profile={selection['selected']} "
        f"selection_reason={selection['reason']}"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--variant", choices=sorted(VARIANTS), default=None)
    parser.add_argument("--target-dir", type=Path, default=None)
    parser.add_argument("--profile", choices=PROFILES, default="isolated")
    parser.add_argument("--shared-target-dir", type=Path, default=None)
    parser.add_argument("--worktree", type=Path, default=None)
    parser.add_argument("--command", default=None)
    parser.add_argument("--features", default="")
    parser.add_argument("--target", default=None)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--out", type=Path, default=None)
    parser.add_argument("--aggregate", type=Path, default=None)
    args = parser.parse_args()

    if args.aggregate:
        records = [
            json.loads(line)
            for line in args.aggregate.read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]
        print_summary(aggregate(records))
        print_comparison(build_comparison(records))
        return 0

    if not args.variant:
        parser.error("--variant is required unless --aggregate is given")
    if args.runs < 5:
        print(
            "WARNING runs<5 does not meet the HDB-126 acceptance minimum",
            file=sys.stderr,
        )
    command, cold = VARIANTS[args.variant]
    if args.command:
        command = args.command
    worktree = args.worktree or REPO_ROOT
    key = compatibility_key(
        target=args.target,
        features=args.features,
        lockfile=worktree / "Cargo.lock",
    )
    fingerprint = compatibility_fingerprint(key)
    print(
        f"profile={args.profile} worktree={worktree} "
        f"fingerprint={fingerprint} key={json.dumps(key, sort_keys=True)}",
        flush=True,
    )
    if args.profile == "absent":
        base_dir = args.target_dir or Path(
            tempfile.mkdtemp(prefix="hdb147-absent-")
        )
    elif args.profile == "shared":
        base_dir = (
            args.shared_target_dir
            or args.target_dir
            or Path(tempfile.mkdtemp(prefix="hdb147-shared-"))
        )
    elif args.profile == "cache-compatible":
        base_dir = args.target_dir or Path(
            tempfile.mkdtemp(prefix="hdb147-compat-")
        )
    else:
        base_dir = args.target_dir or Path(
            tempfile.mkdtemp(prefix="hdb126-bench-")
        )
    print(f"bench_base_dir={base_dir}", flush=True)
    base_dir.mkdir(parents=True, exist_ok=True)
    stored = load_stored_key(base_dir)
    assessment = assess_compatibility(stored, key)
    if args.profile in ("shared", "cache-compatible") and stored is None:
        save_stored_key(base_dir, key)
    records = []
    handle = args.out.open("a", encoding="utf-8") if args.out else None
    try:
        for index in range(1, args.runs + 1):
            if args.profile == "absent":
                effective_dir = Path(
                    tempfile.mkdtemp(
                        prefix="hdb147-absent-run-", dir=base_dir
                    )
                )
            else:
                effective_dir = resolve_target_dir(
                    args.profile, base_dir, key, stored
                )
            record = run_once(
                args.variant,
                command,
                cold,
                index,
                effective_dir,
                worktree=worktree,
                profile=args.profile,
                compat_key=key,
                assessment=assessment,
            )
            if args.profile == "absent":
                shutil.rmtree(effective_dir, ignore_errors=True)
                record["targetDirRemoved"] = True
            records.append(record)
            print(
                f"run variant={record['variant']} n={index} "
                f"profile={args.profile} "
                f"wall_s={record['wallS']} cpu_s={record['cpuS']} "
                f"lock_wait_s={record['lockWaitS']} "
                f"disk_delta_bytes={record['diskDeltaBytes']} "
                f"exit={record['exitCode']} "
                f"reused={record['reusedCompilation']}",
                flush=True,
            )
            if handle:
                handle.write(json.dumps(record) + "\n")
                handle.flush()
    finally:
        if handle:
            handle.close()
    print_summary(aggregate(records))
    print_comparison(build_comparison(records))
    return 0


if __name__ == "__main__":
    sys.exit(main())
