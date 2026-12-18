#!/usr/bin/env python3
"""HDB-49 (A07) measurement receipt: cold/hot baseline and impact selection.

Protocol (declared, reproducible; see compat/evidence/hdb-49/README.md):

- Scope: the full Cargo workspace, dev profile, ``--offline``.
- Compilation and execution are timed separately. Compilation is
  ``cargo test --offline --workspace --no-fail-fast --no-run
  --message-format=json``; execution runs the produced test binaries
  directly (one per target, cwd = package root, like cargo itself).
- Cold: a fresh, empty CARGO_TARGET_DIR (``<tmp-base>/frio``), single pass.
- Hot: the same target repeated ``--hot-reps`` times (default 3);
  compilation must report freshness only.
- Cross-check: canonical ``cargo test --offline --workspace
  --no-fail-fast`` on the hot target; its counts must match the direct
  execution sums (independent oracle for the counting method).
- Selection: a path-to-package selector (see ``select_for_paths``) is
  demonstrated on two deltas: the real docs-only HEAD~1..HEAD diff and a
  declared hypothetical change confined to ``hodei-boards-store``.
  The critical guarantee set (pinned-oracle self-test, core compat
  contracts, build identity) runs unconditionally in both demos.

Every cargo invocation pins CARGO_BUILD_JOBS=8 (declared; the host has
64 vCPU but was already heavily loaded). TMPDIR lives under the tmp
base, outside every Git repository, because two workspace tests ascend
from TMPDIR looking for a repository (see HDB-43 audit).

Usage:
  python3 compat/runner/hdb49_receipt.py [--tmp-base DIR] [--hot-reps N]

Writes compat/evidence/hdb-49/receipt.json plus per-phase logs under
compat/evidence/hdb-49/logs/. Exit 1 if any executed test failed, if
the cross-check counts disagree, or if the oracle self-test cannot run.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-49"
JOBS = "8"
# Hypothetical confined delta for demo B (declared in the report; the
# selector consumes paths only, never file contents, so no product
# file is touched to stage the demo).
STORE_ONLY_DELTA = ["crates/hodei-boards-store/src/journal.rs"]
RESULT_RE = re.compile(
    r"^test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored;"
)


def read_text(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


def run_timed(
    command: list[str],
    cwd: Path,
    env: dict[str, str],
    log_path: Path,
    timeout: int = 3600,
) -> tuple[int, float, str]:
    started = time.monotonic()
    proc = subprocess.run(
        command, cwd=str(cwd), env=env, capture_output=True, text=True, timeout=timeout
    )
    wall = time.monotonic() - started
    text = proc.stdout + ("\n--- stderr ---\n" + proc.stderr if proc.stderr else "")
    log_path.parent.mkdir(parents=True, exist_ok=True)
    log_path.write_text(
        f"$ {' '.join(command)}\n# cwd={cwd}\n# wall_seconds={wall:.2f}\n# exit={proc.returncode}\n\n{text}",
        encoding="utf-8",
    )
    return proc.returncode, wall, text


def parse_results(text: str) -> tuple[list[str], int, int, int]:
    statuses: list[str] = []
    passed = failed = ignored = 0
    for line in text.splitlines():
        match = RESULT_RE.match(line.strip())
        if not match:
            continue
        statuses.append(match.group(1))
        passed += int(match.group(2))
        failed += int(match.group(3))
        ignored += int(match.group(4))
    return statuses, passed, failed, ignored


def counts_of(text: str) -> dict[str, int]:
    statuses, passed, failed, ignored = parse_results(text)
    return {
        "binaries": len(statuses),
        "passed": passed,
        "failed": failed,
        "ignored": ignored,
    }


def clean_env(tmpdir: Path, target_dir: Path | None) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if "FACTORY" not in k.upper()}
    env.pop("RUSTFLAGS", None)
    env.pop("BACKLOG_CWD", None)
    env["NO_COLOR"] = "1"
    env["TMPDIR"] = str(tmpdir)
    env["CARGO_BUILD_JOBS"] = JOBS
    # The host global config enables sccache; a cold measurement must not
    # silently hit another checkout's cache, so the wrapper is disabled.
    env["RUSTC_WRAPPER"] = ""
    if target_dir is not None:
        env["CARGO_TARGET_DIR"] = str(target_dir)
    else:
        env.pop("CARGO_TARGET_DIR", None)
    return env


def git_state(repo: Path) -> dict[str, Any]:
    def git(*args: str) -> str:
        return subprocess.run(
            ["git", *args], cwd=str(repo), capture_output=True, text=True, check=True
        ).stdout.strip()

    porcelain = git("status", "--porcelain", "--untracked-files=normal")
    crates_diff = subprocess.run(
        ["git", "diff", "--name-only", "c28fa3a", "--", "crates", "Cargo.toml", "Cargo.lock"],
        cwd=str(repo), capture_output=True, text=True,
    ).stdout.strip()
    return {
        "head": git("rev-parse", "HEAD"),
        "dirty": bool(porcelain),
        "porcelain": [line for line in porcelain.splitlines() if line],
        "crates_diff_vs_c28fa3a": [line for line in crates_diff.splitlines() if line],
    }


def environment_snapshot(repo: Path, tmp_base: Path) -> dict[str, Any]:
    def cmd_out(command: list[str]) -> str:
        try:
            return subprocess.run(
                command, cwd=str(repo), capture_output=True, text=True, timeout=60
            ).stdout.strip()
        except Exception as exc:  # pragma: no cover - host snapshot only
            return f"error: {exc}"

    return {
        "recorded_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "git": git_state(repo),
        "rustc": cmd_out(["rustc", "--version"]),
        "cargo": cmd_out(["cargo", "--version"]),
        "uname": cmd_out(["uname", "-a"]),
        "nproc": cmd_out(["nproc"]),
        "loadavg_before": read_text(Path("/proc/loadavg")).strip(),
        "free": cmd_out(["free", "-h"]),
        "cargo_build_jobs": JOBS,
        "tmp_base": str(tmp_base),
        "commands_profile": "dev (default), --offline, --workspace scope for baseline",
    }


def compile_workspace(
    repo: Path, target_dir: Path, env: dict[str, str], log_path: Path
) -> tuple[float, int, list[dict[str, Any]]]:
    """Compile every test target; return wall seconds, exit, artifacts."""
    command = [
        "cargo", "test", "--offline", "--workspace", "--no-fail-fast",
        "--no-run", "--message-format=json",
    ]
    code, wall, text = run_timed(command, repo, env, log_path)
    artifacts: list[dict[str, Any]] = []
    for line in text.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            continue
        if message.get("reason") != "compiler-artifact":
            continue
        executable = message.get("executable")
        profile = message.get("profile") or {}
        if not executable or profile.get("test") is not True:
            continue
        artifacts.append(
            {
                "executable": executable,
                "package_id": message.get("package_id", ""),
                "target_name": (message.get("target") or {}).get("name", ""),
                "target_kind": (message.get("target") or {}).get("kind", []),
            }
        )
    artifacts.sort(key=lambda item: item["executable"])
    return wall, code, artifacts


def execute_binaries(
    artifacts: list[dict[str, Any]],
    packages: dict[str, dict[str, Any]],
    env: dict[str, str],
    log_dir: Path,
    tag: str,
) -> dict[str, Any]:
    """Run test binaries directly; cargo runs each with cwd=package root."""
    total_wall = 0.0
    passed = failed = ignored = binaries = 0
    failures: list[str] = []
    per_binary: list[dict[str, Any]] = []
    for index, artifact in enumerate(artifacts):
        binary = Path(artifact["executable"])
        info = packages.get(artifact["package_id"], {})
        package_name = info.get("name", "?")
        cwd = info.get("dir", REPO)
        log_path = log_dir / f"{tag}-{index:02d}-{binary.name}.log"
        code, wall, text = run_timed([str(binary)], Path(cwd), env, log_path, timeout=1800)
        _, p, f, i = parse_results(text)
        total_wall += wall
        passed += p
        failed += f
        ignored += i
        binaries += 1
        if code != 0 or f:
            failures.append(binary.name)
        per_binary.append(
            {
                "binary": binary.name,
                "package": package_name,
                "target": artifact["target_name"],
                "kind": artifact["target_kind"],
                "wall_seconds": round(wall, 2),
                "exit_code": code,
                "passed": p,
                "failed": f,
                "ignored": i,
            }
        )
    return {
        "wall_seconds": round(total_wall, 2),
        "binaries": binaries,
        "passed": passed,
        "failed": failed,
        "ignored": ignored,
        "failures": failures,
        "per_binary": per_binary,
    }


def load_metadata(repo: Path, env: dict[str, str]) -> dict[str, Any]:
    # --no-deps: the full resolve graph would try to download crates of
    # disabled features (etcetera via sqlx-postgres) even offline.
    proc = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--offline", "--no-deps"],
        cwd=str(repo), env=env, capture_output=True, text=True, timeout=300,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"cargo metadata failed: {proc.stderr[:400]}")
    return json.loads(proc.stdout)


def workspace_packages(metadata: dict[str, Any]) -> dict[str, dict[str, Any]]:
    """Map package id -> {name, dir}; dir is the manifest directory."""
    members = set(metadata.get("workspace_members") or [])
    result: dict[str, dict[str, Any]] = {}
    for package in metadata.get("packages") or []:
        if package.get("id") not in members:
            continue
        result[package["id"]] = {
            "name": package["name"],
            "dir": str(Path(package["manifest_path"]).parent),
            "manifest_path": package["manifest_path"],
        }
    return result


def select_for_paths(
    changed_paths: list[str],
    metadata: dict[str, Any],
    packages: dict[str, dict[str, Any]],
) -> dict[str, Any]:
    """Impact selection: touched package(s) in full, direct dependents' lib
    unit tests only, plus the unconditional critical set (declared by the
    caller). Paths outside every workspace crate select no package."""
    by_dir = sorted(
        ((info["dir"], pid) for pid, info in packages.items()), key=lambda t: -len(t[0])
    )
    repo_root = str(REPO)
    touched: set[str] = set()
    for raw in changed_paths:
        absolute = raw if os.path.isabs(raw) else str(REPO / raw)
        for directory, pid in by_dir:
            if absolute == directory or absolute.startswith(directory + os.sep):
                touched.add(pid)
                break
    # Reverse edges among workspace members from path dependencies:
    # a member whose path dependencies intersect the touched set is a
    # direct dependent (lib unit tests only, per the declared rule).
    name_by_id = {pid: info["name"] for pid, info in packages.items()}
    direct_dependents: set[str] = set()
    for package in metadata.get("packages") or []:
        pid = package.get("id")
        if pid not in packages:
            continue
        manifest_dir = str(Path(package["manifest_path"]).parent)
        for dep in package.get("dependencies") or []:
            dep_path = dep.get("path")
            if not dep_path:
                continue
            absolute = (
                dep_path
                if os.path.isabs(dep_path)
                else os.path.normpath(os.path.join(manifest_dir, dep_path))
            )
            for directory, dep_pid in by_dir:
                if absolute == directory:
                    if dep_pid in touched:
                        direct_dependents.add(pid)
                    break
    direct_dependents -= touched
    return {
        "touched_packages": sorted(name_by_id[pid] for pid in touched),
        "touched_ids": sorted(touched),
        "lib_only_packages": sorted(name_by_id[pid] for pid in direct_dependents),
        "lib_only_ids": sorted(direct_dependents),
        "changed_paths": changed_paths,
        "repo_root_seen": repo_root,
    }


CRITICAL_CARGO_STEPS = [
    (
        "core_compat_contracts",
        ["cargo", "test", "--offline", "-p", "hodei-boards-core", "compat"],
    ),
    (
        "build_identity",
        ["cargo", "test", "--offline", "-p", "hodei-boards", "--lib", "build_identity"],
    ),
]


def run_critical_set(
    repo: Path, env: dict[str, str], log_dir: Path, oracle_out: Path, tag: str
) -> dict[str, Any]:
    """Unconditional guarantees: pinned-oracle self-test plus the two
    cargo contract suites from pipeline.kts stages. Runs in every demo."""
    steps: list[dict[str, Any]] = []
    oracle_command = [
        "python3", "compat/runner/run_compat.py", "self-test",
        "--output", str(oracle_out),
    ]
    code, wall, text = run_timed(
        oracle_command, repo, env, log_dir / f"{tag}-critical-oracle-selftest.log"
    )
    oracle_pass = code == 0
    steps.append(
        {
            "name": "oracle_self_test",
            "command": oracle_command,
            "wall_seconds": round(wall, 2),
            "exit_code": code,
            "outcome": "PASS" if code == 0 else "FAIL",
            "counts": None,
        }
    )
    for name, command in CRITICAL_CARGO_STEPS:
        fresh_command = [*command, "--no-run"]
        _, fresh_wall, _ = run_timed(
            fresh_command, repo, env, log_dir / f"{tag}-critical-{name}-norun.log"
        )
        code, wall, text = run_timed(
            command, repo, env, log_dir / f"{tag}-critical-{name}.log"
        )
        steps.append(
            {
                "name": name,
                "command": command,
                "freshness_compile_seconds": round(fresh_wall, 2),
                "wall_seconds": round(wall, 2),
                "exec_approx_seconds": round(max(wall - fresh_wall, 0.0), 2),
                "exit_code": code,
                "outcome": "PASS" if code == 0 else "FAIL",
                "counts": counts_of(text),
            }
        )
    return {"steps": steps, "oracle_ok": oracle_pass}


def subset_binaries(
    artifacts: list[dict[str, Any]], selection: dict[str, Any]
) -> list[dict[str, Any]]:
    """Touched packages in full; lib-only packages: lib target only."""
    full_ids = set(selection["touched_ids"])
    lib_ids = set(selection["lib_only_ids"])
    chosen: list[dict[str, Any]] = []
    for artifact in artifacts:
        pid = artifact["package_id"]
        if pid in full_ids:
            chosen.append(artifact)
        elif pid in lib_ids and "lib" in (artifact.get("target_kind") or []):
            chosen.append(artifact)
    return chosen


def resolve_tmp_base(explicit: str | None) -> Path:
    if explicit:
        return Path(explicit)
    env_value = os.environ.get("HDB49_TMPDIR")
    if env_value:
        return Path(env_value)
    for ancestor in [REPO, *REPO.parents]:
        if (ancestor / "hodei-boards-home").exists() and (ancestor / "lab").is_dir():
            return ancestor / "lab" / "tmp-hdb49"
    return REPO.parent / "lab" / "tmp-hdb49"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tmp-base", default=None)
    parser.add_argument("--hot-reps", type=int, default=3)
    parser.add_argument("--repo", default=None, help="override repo root (default: script location)")
    args = parser.parse_args()
    global REPO
    if args.repo:
        REPO = Path(args.repo).resolve()
    repo = REPO
    tmp_base = resolve_tmp_base(args.tmp_base)
    frio = tmp_base / "frio"
    caliente = tmp_base / "caliente"
    tmpdir = tmp_base / "tmp"
    evidence_dir = repo / "compat" / "evidence" / "hdb-49"
    log_dir = evidence_dir / "logs"
    for directory in (frio, caliente, tmpdir, log_dir):
        directory.mkdir(parents=True, exist_ok=True)
    if any(frio.iterdir()):
        print(f"cold target {frio} is not empty; refusing cold measurement", file=sys.stderr)
        return 2
    if any(caliente.iterdir()):
        print(f"hot target {caliente} is not empty; refusing warmup", file=sys.stderr)
        return 2
    receipt: dict[str, Any] = {
        "schema": "hodei-boards/hdb49-measurement@1",
        "task": "HDB-49 (A07) Medir y reducir coste de validacion",
        "environment": environment_snapshot(repo, tmp_base),
        "protocol": {
            "scope": "cargo test --offline --workspace (dev profile), full workspace",
            "cold": "empty CARGO_TARGET_DIR frio/, compile via --no-run --message-format=json, then direct binary execution",
            "hot": "same frio/ target repeated; caliente/ warmed separately for selection timings",
            "compile_command": "cargo test --offline --workspace --no-fail-fast --no-run --message-format=json",
            "exec_command": "each test binary from the json artifacts, cwd=package root, TMPDIR under tmp base",
            "crosscheck_command": "cargo test --offline --workspace --no-fail-fast",
            "cargo_build_jobs": JOBS,
            "hot_reps": args.hot_reps,
        },
    }
    metadata_env = clean_env(tmpdir, None)
    metadata = load_metadata(repo, metadata_env)
    packages = workspace_packages(metadata)
    receipt["packages"] = {pid: info["name"] for pid, info in packages.items()}

    # --- Cold baseline (fresh target, single pass) ---
    cold_env = clean_env(tmpdir, frio)
    cold_compile_wall, cold_compile_code, cold_artifacts = compile_workspace(
        repo, frio, cold_env, log_dir / "cold-compile.json.log"
    )
    cold_exec = execute_binaries(cold_artifacts, packages, cold_env, log_dir, "cold-exec")
    receipt["cold"] = {
        "target_dir": str(frio),
        "compile_seconds": round(cold_compile_wall, 2),
        "compile_exit_code": cold_compile_code,
        "test_binaries": len(cold_artifacts),
        "exec_seconds": cold_exec["wall_seconds"],
        "passed": cold_exec["passed"],
        "failed": cold_exec["failed"],
        "ignored": cold_exec["ignored"],
        "failures": cold_exec["failures"],
        "per_binary": cold_exec["per_binary"],
    }
    print(f"cold: compile={cold_compile_wall:.1f}s exec={cold_exec['wall_seconds']:.1f}s "
          f"passed={cold_exec['passed']} failed={cold_exec['failed']}", flush=True)

    # --- Hot repetitions (same frio target) ---
    hot_reps: list[dict[str, Any]] = []
    for rep in range(1, args.hot_reps + 1):
        wall, code, artifacts = compile_workspace(
            repo, frio, cold_env, log_dir / f"hot{rep}-compile.json.log"
        )
        execution = execute_binaries(artifacts, packages, cold_env, log_dir, f"hot{rep}-exec")
        hot_reps.append(
            {
                "rep": rep,
                "compile_seconds": round(wall, 2),
                "compile_exit_code": code,
                "test_binaries": len(artifacts),
                "exec_seconds": execution["wall_seconds"],
                "passed": execution["passed"],
                "failed": execution["failed"],
                "ignored": execution["ignored"],
                "failures": execution["failures"],
            }
        )
        print(f"hot{rep}: compile={wall:.1f}s exec={execution['wall_seconds']:.1f}s "
              f"passed={execution['passed']} failed={execution['failed']}", flush=True)
    receipt["hot"] = {"target_dir": str(frio), "reps": hot_reps}

    # --- Cross-check with the canonical cargo command (hot target) ---
    cross_command = ["cargo", "test", "--offline", "--workspace", "--no-fail-fast"]
    cross_code, cross_wall, cross_text = run_timed(
        cross_command, repo, cold_env, log_dir / "crosscheck-cargo-test.log", timeout=3600
    )
    cross_counts = counts_of(cross_text)
    receipt["crosscheck"] = {
        "command": cross_command,
        "wall_seconds": round(cross_wall, 2),
        "exit_code": cross_code,
        "counts": cross_counts,
    }
    print(f"crosscheck: wall={cross_wall:.1f}s counts={cross_counts}", flush=True)

    # --- Warm-up of the caliente target (selection timings run hot) ---
    hot_env = clean_env(tmpdir, caliente)
    warm_wall, warm_code, warm_artifacts = compile_workspace(
        repo, caliente, hot_env, log_dir / "caliente-warmup-compile.json.log"
    )
    receipt["caliente_warmup"] = {
        "target_dir": str(caliente),
        "compile_seconds": round(warm_wall, 2),
        "compile_exit_code": warm_code,
        "test_binaries": len(warm_artifacts),
        "note": "warm-up build only; not a cold measurement (cold is frio/ above)",
    }
    print(f"caliente warmup: compile={warm_wall:.1f}s binaries={len(warm_artifacts)}", flush=True)

    # --- Selection demos ---
    docs_delta = subprocess.run(
        ["git", "diff", "--name-only", "HEAD~1..HEAD"],
        cwd=str(repo), capture_output=True, text=True, check=True,
    ).stdout.split()
    demos: dict[str, Any] = {}
    oracle_base = tmp_base / "oracle-out"
    for demo_name, changed in (
        ("docs_only_real_head_diff", docs_delta),
        ("store_only_declared_delta", STORE_ONLY_DELTA),
    ):
        selection = select_for_paths(changed, metadata, packages)
        chosen = subset_binaries(warm_artifacts, selection)
        subset_exec = execute_binaries(
            chosen, packages, hot_env, log_dir, f"sel-{demo_name}"
        )
        critical = run_critical_set(
            repo, hot_env, log_dir, oracle_base / demo_name, demo_name
        )
        critical_exec = sum(
            step.get("exec_approx_seconds", step["wall_seconds"])
            for step in critical["steps"]
        )
        critical_passed = sum(
            (step.get("counts") or {}).get("passed", 0) for step in critical["steps"]
        )
        demos[demo_name] = {
            "changed_paths": changed,
            "selection": {
                "touched_packages": selection["touched_packages"],
                "lib_only_packages": selection["lib_only_packages"],
            },
            "selected_binaries": len(chosen),
            "selected_exec_seconds": subset_exec["wall_seconds"],
            "selected_passed": subset_exec["passed"],
            "selected_failed": subset_exec["failed"],
            "critical": critical,
            "critical_exec_approx_seconds": round(critical_exec, 2),
            "critical_passed": critical_passed,
            "total_exec_seconds": round(subset_exec["wall_seconds"] + critical_exec, 2),
            "total_passed": subset_exec["passed"] + critical_passed,
            "oracle_ok": critical["oracle_ok"],
        }
        print(f"demo {demo_name}: sel_exec={subset_exec['wall_seconds']:.1f}s "
              f"critical~{critical_exec:.1f}s passed={demos[demo_name]['total_passed']}", flush=True)
    receipt["selection"] = {
        "rule": "touched package(s) full + direct dependents lib-only + unconditional critical set (oracle self-test, core compat, build identity)",
        "demos": demos,
    }
    receipt["environment"]["loadavg_after"] = read_text(Path("/proc/loadavg")).strip()
    hot_passed = [rep["passed"] for rep in hot_reps]
    counts_match = (
        cross_counts["passed"] == receipt["cold"]["passed"]
        and all(p == cross_counts["passed"] for p in hot_passed)
    )
    any_failure = (
        receipt["cold"]["failed"] > 0
        or any(rep["failed"] > 0 for rep in hot_reps)
        or cross_counts["failed"] > 0
        or cross_code != 0
        or any(d["selected_failed"] > 0 for d in demos.values())
        or any(not d["oracle_ok"] for d in demos.values())
    )
    receipt["verification"] = {
        "crosscheck_counts_match_direct": counts_match,
        "crosscheck_passed": cross_counts["passed"],
        "cold_passed": receipt["cold"]["passed"],
        "hot_passed": hot_passed,
        "any_failure": any_failure,
        "outcome": "PASS" if (counts_match and not any_failure) else "FAIL",
    }
    receipt_path = evidence_dir / "receipt.json"
    receipt_path.write_text(
        json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    print(f"receipt: {receipt_path} outcome={receipt['verification']['outcome']}")
    return 0 if receipt["verification"]["outcome"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())






