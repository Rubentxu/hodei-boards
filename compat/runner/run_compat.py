#!/usr/bin/env python3
"""Local compatibility runner for the pinned Backlog.md oracle.

The runner prepares independent copies of a versioned fixture, executes a
scenario, stores stdout/stderr/exit code, file trees and git status, normalizes
only declared noise, compares evidence and classifies the result as PASS,
FAIL, BLOCKED, NOT_RUN or STALE. It never downloads or installs anything.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import queue
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_LOCK = REPO_ROOT / "compat" / "oracle.lock"
DEFAULT_SCENARIO = REPO_ROOT / "compat" / "scenarios" / "create-view-edit.json"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "latest"

STATE_PASS = "PASS"
STATE_FAIL = "FAIL"
STATE_BLOCKED = "BLOCKED"
STATE_NOT_RUN = "NOT_RUN"
STATE_STALE = "STALE"


class RunnerStop(Exception):
    """A non-executed state with a terminal classification."""

    def __init__(self, outcome: str, reason: str) -> None:
        super().__init__(reason)
        self.outcome = outcome
        self.reason = reason


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def workspace_root() -> Path:
    for candidate in [REPO_ROOT, *REPO_ROOT.parents]:
        if (candidate / "lab" / "backlog-md-oracle").exists():
            return candidate
    return REPO_ROOT.parent


def load_toml(path: Path) -> dict[str, Any]:
    import tomllib

    return tomllib.loads(path.read_text(encoding="utf-8"))


def load_json(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def scenario_identity(scenario: dict[str, Any]) -> dict[str, Any]:
    reference = scenario["reference"]
    return {
        "id": scenario["id"],
        "reference_commit": reference["commit"],
        "reference_digest": reference["source_digest"],
        "fixture": scenario["fixture"],
        "steps": [step["name"] for step in scenario["steps"]],
        "normalizations": [entry["name"] for entry in scenario["normalizations"]],
    }


def check_reference(scenario: dict[str, Any], lock: dict[str, Any]) -> None:
    snapshot = lock["snapshot"]
    reference = scenario["reference"]
    if reference["commit"] != snapshot["commit"]:
        raise RunnerStop(
            STATE_STALE,
            f"scenario commit {reference['commit']} differs from oracle.lock {snapshot['commit']}",
        )
    if reference["source_digest"] != snapshot["source_digest"]:
        raise RunnerStop(
            STATE_STALE,
            f"scenario source digest {reference['source_digest']} differs from oracle.lock {snapshot['source_digest']}",
        )


def fixture_tree_digest(directory: Path) -> str:
    digest = hashlib.sha256()
    for path in sorted(directory.rglob("*")):
        if not path.is_file():
            continue
        relative = path.relative_to(directory)
        if relative.parts and relative.parts[0] == ".git":
            continue
        digest.update(relative.as_posix().encode("utf-8"))
        digest.update(b"\0")
        digest.update(sha256_file(path).encode("utf-8"))
        digest.update(b"\n")
    return digest.hexdigest()


def check_fixture_profile(scenario: dict[str, Any], lock: dict[str, Any]) -> None:
    fixture = REPO_ROOT / scenario["fixture"]
    if not fixture.is_dir():
        raise RunnerStop(STATE_BLOCKED, f"fixture directory is missing: {fixture}")
    lock_fixture = lock["configuration_profile"]["fixture"]
    config_relative = scenario.get("fixture_config", "backlog/config.yml")
    config_path = fixture / config_relative
    expected = scenario.get("fixture_config_sha256")
    if not config_path.is_file():
        if scenario["fixture"] == lock_fixture or expected is not None:
            raise RunnerStop(STATE_BLOCKED, f"fixture config is missing: {config_path}")
    else:
        if expected is None and scenario["fixture"] == lock_fixture:
            expected = lock["configuration_profile"]["fixture_config_sha256"]
        if expected is not None:
            actual = sha256_file(config_path)
            if actual != expected:
                raise RunnerStop(
                    STATE_STALE,
                    f"fixture config digest {actual} differs from oracle.lock {expected}",
                )
    expected_tree = scenario.get("fixture_tree_sha256")
    if expected_tree is not None:
        actual_tree = fixture_tree_digest(fixture)
        if actual_tree != expected_tree:
            raise RunnerStop(
                STATE_STALE,
                f"fixture tree digest {actual_tree} differs from scenario {expected_tree}",
            )


def resolve_oracle(lock: dict[str, Any], override: str | None) -> dict[str, str]:
    executable = lock["executable"]
    if override:
        path = Path(override)
    else:
        path = workspace_root() / executable["path"]
    if not path.is_file():
        raise RunnerStop(STATE_BLOCKED, f"oracle executable not found: {path}")
    if not os.access(path, os.X_OK):
        raise RunnerStop(STATE_BLOCKED, f"oracle executable is not executable: {path}")
    digest = sha256_file(path)
    if digest != executable["sha256"]:
        raise RunnerStop(
            STATE_STALE,
            f"oracle executable digest {digest} differs from oracle.lock {executable['sha256']}",
        )
    return {
        "path": str(path.resolve()),
        "sha256": digest,
        "runtime": f"bun {lock['host']['bun']} embedded in official bun build artifact",
    }


def run_environment(scenario: dict[str, Any]) -> dict[str, str]:
    env = dict(os.environ)
    settings = scenario.get("environment", {})
    for key in settings.get("remove", []):
        env.pop(key, None)
    for key, value in settings.items():
        if key != "remove":
            env[key] = str(value)
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    env["GIT_CONFIG_GLOBAL"] = "/dev/null"
    env["GIT_TERMINAL_PROMPT"] = "0"
    return env


def normalize_text(text: str, scenario: dict[str, Any], workdir: str) -> str:
    normalized = text
    for entry in scenario["normalizations"]:
        name = entry["name"]
        replacement = entry["replacement"]
        if name == "workdir" and entry["kind"] == "literal-prefix":
            if workdir:
                normalized = normalized.replace(workdir, replacement)
                normalized = normalized.replace(str(Path(workdir).resolve()), replacement)
        elif name == "timestamps" and entry["kind"] == "regex":
            normalized = re.sub(entry["pattern"], replacement, normalized)
        else:
            raise RunnerStop(STATE_BLOCKED, f"unsupported normalization declaration: {entry}")
    return normalized


def capture_files(workdir: Path) -> dict[str, str]:
    files: dict[str, str] = {}
    for path in sorted(workdir.rglob("*")):
        if not path.is_file():
            continue
        relative = path.relative_to(workdir)
        if relative.parts and relative.parts[0] == ".git":
            continue
        files[relative.as_posix()] = path.read_text(encoding="utf-8", errors="replace")
    return files


def capture_directories(workdir: Path) -> list[str]:
    directories: list[str] = []
    for path in sorted(workdir.rglob("*")):
        if not path.is_dir():
            continue
        relative = path.relative_to(workdir)
        if relative.parts and relative.parts[0] == ".git":
            continue
        directories.append(relative.as_posix())
    return directories


def capture_raw_texts(workdir: Path) -> dict[str, str]:
    """Read files without universal-newline conversion for byte-level observers."""
    raw: dict[str, str] = {}
    for path in sorted(workdir.rglob("*")):
        if path.is_symlink() or not path.is_file():
            continue
        relative = path.relative_to(workdir)
        if relative.parts and relative.parts[0] == ".git":
            continue
        raw[relative.as_posix()] = path.read_bytes().decode("utf-8", errors="replace")
    return raw


def capture_symlinks(workdir: Path) -> list[str]:
    links: list[str] = []
    for path in sorted(workdir.rglob("*")):
        if not path.is_symlink():
            continue
        relative = path.relative_to(workdir)
        if relative.parts and relative.parts[0] == ".git":
            continue
        try:
            target = os.readlink(path)
        except OSError:
            target = "<unreadable>"
        links.append(f"{relative.as_posix()} -> {target}")
    return sorted(links)


def capture_modes(workdir: Path) -> list[str]:
    modes: list[str] = []
    for path in sorted(workdir.rglob("*")):
        if path.is_symlink() or not path.is_file():
            continue
        relative = path.relative_to(workdir)
        if relative.parts and relative.parts[0] == ".git":
            continue
        try:
            mode = path.stat().st_mode & 0o777
        except OSError:
            continue
        modes.append(f"{relative.as_posix()} {mode:04o}")
    return sorted(modes)


def capture_locks(workdir: Path) -> list[str]:
    entries: list[str] = []
    for path in sorted(workdir.rglob("*")):
        relative = path.relative_to(workdir)
        posix = relative.as_posix()
        if not (posix == "backlog/.locks" or posix.startswith("backlog/.locks/") or "/backlog.md/locks" in f"/{posix}"):
            continue
        if path.is_symlink():
            kind = "symlink"
        elif path.is_dir():
            kind = "dir"
        elif path.is_file():
            kind = "file"
        else:
            kind = "other"
        entries.append(f"{posix} ({kind})")
    return sorted(entries)


def capture_residue(workdir: Path) -> list[str]:
    residue: list[str] = []
    for path in sorted(workdir.rglob("*")):
        relative = path.relative_to(workdir)
        if relative.parts and relative.parts[0] == ".git":
            continue
        name = path.name
        if ".tmp" in name or name.endswith("~") or name.startswith(".~"):
            residue.append(relative.as_posix())
    return sorted(residue)


def step_environment(
    base_env: dict[str, str], step: dict[str, Any], workdir: Path
) -> dict[str, str]:
    env = dict(base_env)
    resolved = str(workdir.resolve())
    for key, value in step.get("environment", {}).items():
        env[key] = str(value).replace("{WORKDIR}", resolved)
    return env


def git_command(args: list[str], cwd: Path, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null", *args],
        cwd=cwd,
        env=env,
        check=True,
        capture_output=True,
        text=True,
    )


def capture_git_observation(
    workdir: Path, scenario: dict[str, Any], env: dict[str, str]
) -> dict[str, Any]:
    """Capture Git state independent of object hashes and commit timestamps.

    Commits are identified by subject and name-status against their ref, the
    index by content digests after declared normalizations, and worktrees by
    paths normalized through the declared workdir rule.
    """
    if not (workdir / ".git").exists():
        return {"repository": False}
    resolved = str(workdir.resolve())

    def run(args: list[str]) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [
                "git",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                *args,
            ],
            cwd=workdir,
            env=env,
            capture_output=True,
            text=True,
        )

    def norm(text: str) -> str:
        return normalize_text(text, scenario, resolved)

    branch = run(["symbolic-ref", "--short", "-q", "HEAD"]).stdout.strip() or "detached"
    refs: dict[str, list[dict[str, Any]]] = {}
    for ref in [line.strip() for line in run(["for-each-ref", "--sort=refname", "--format=%(refname)"]).stdout.splitlines() if line.strip()]:
        log = run(["log", "--reverse", "--no-renames", "--format=commit:%s", "--name-status", ref])
        entries: list[dict[str, Any]] = []
        current: dict[str, Any] | None = None
        for line in log.stdout.splitlines():
            if line.startswith("commit:"):
                if current is not None:
                    entries.append(current)
                current = {"subject": norm(line[len("commit:"):]), "changes": []}
            elif line.strip() and current is not None:
                parts = line.split("\t")
                current["changes"].append("\t".join([parts[0], *[norm(part) for part in parts[1:]]]))
        if current is not None:
            entries.append(current)
        refs[ref] = entries
    index_entries: list[str] = []
    listing = run(["ls-files", "--stage"])
    if listing.returncode == 0:
        for line in listing.stdout.splitlines():
            if not line.strip():
                continue
            meta, path = line.split("\t", 1)
            mode, blob, stage = meta.split()[:3]
            blob_proc = run(["cat-file", "-p", blob])
            content = norm(blob_proc.stdout) if blob_proc.returncode == 0 else "<unreadable>"
            digest = hashlib.sha256(content.encode("utf-8")).hexdigest()
            index_entries.append(f"{mode} {stage} {norm(path)} {digest}")
    worktrees = [
        norm(line)
        for line in run(["worktree", "list", "--porcelain"]).stdout.splitlines()
        if not line.startswith("HEAD ")
    ]
    hooks: list[str] = []
    hooks_dir = workdir / ".git" / "hooks"
    if hooks_dir.is_dir():
        for hook in sorted(hooks_dir.iterdir()):
            if hook.is_file() and not hook.name.endswith(".sample"):
                content = norm(hook.read_text(encoding="utf-8", errors="replace"))
                digest = hashlib.sha256(content.encode("utf-8")).hexdigest()
                hooks.append(f"{hook.name} {hook.stat().st_mode & 0o777:04o} {digest}")
    return {
        "repository": True,
        "head": branch,
        "refs": refs,
        "index": sorted(index_entries),
        "worktrees": worktrees,
        "hooks": hooks,
    }


def prepare_copy(fixture: Path, workdir: Path, scenario: dict[str, Any], env: dict[str, str]) -> None:
    shutil.copytree(fixture, workdir, dirs_exist_ok=True)
    git = scenario.get("git", {})
    if git.get("init", True):
        branch = git.get("branch", "compat")
        git_command(["init", "-q", "-b", branch], workdir, env)
        git_command(["config", "user.email", "compat@example.invalid"], workdir, env)
        git_command(["config", "user.name", "Compat Runner"], workdir, env)
        if git.get("commit_fixture", True):
            git_command(["add", "-A"], workdir, env)
            git_command(["commit", "-q", "--no-verify", "-m", "fixture baseline"], workdir, env)
    for action in scenario.get("fixture_prepare", []):
        kind = action.get("action")
        target = workdir / action["path"]
        if kind == "mkdir":
            target.mkdir(parents=True, exist_ok=True)
        elif kind == "write":
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(action.get("content", ""), encoding="utf-8")
        elif kind == "symlink":
            target.parent.mkdir(parents=True, exist_ok=True)
            os.symlink(action["target"], target)
        elif kind == "chmod":
            os.chmod(target, int(str(action["mode"]), 8))
        else:
            raise RunnerStop(STATE_BLOCKED, f"unsupported fixture_prepare action: {action}")
    for entry in scenario.get("git_prepare", []):
        args = [
            arg.replace("{WORKDIR}", str(workdir.resolve()))
            for arg in entry.get("args", [])
        ]
        git_command(args, workdir, env)


def run_watch_step(
    command: list[str],
    cwd: Path,
    env: dict[str, str],
    timeout: float,
    stop: str,
    events: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    """Runs a watch step: reads the stream and then stops the process.

    A watch never ends on its own, so the step reads the first complete
    document of the stream, applies any declared events (waiting for a second
    boundary, rewriting a file and reading the next document) and then applies
    the declared termination, recording the exit code the process reports for
    it. The read happens in its own thread so a process that stays silent never
    blocks the runner past the timeout.
    """
    if stop not in {"sigterm", "sigint"}:
        raise RunnerStop(STATE_BLOCKED, f"unsupported watch stop: {stop}")
    process = subprocess.Popen(
        command,
        cwd=cwd,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    assert process.stdout is not None
    pending: "queue.Queue[str | None]" = queue.Queue()

    def read_stream() -> None:
        try:
            for line in process.stdout:  # type: ignore[union-attr]
                pending.put(line)
        finally:
            pending.put(None)

    reader = threading.Thread(target=read_stream, daemon=True)
    reader.start()

    def read_one() -> str:
        document = ""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                line = pending.get(timeout=max(0.05, deadline - time.monotonic()))
            except queue.Empty:
                break
            if line is None:
                break
            document += line
            if line.rstrip("\n") == "}":
                break
        return document

    collected = [read_one()]
    for event in events or []:
        action = event.get("action")
        if action == "align_second":
            now = time.time()
            time.sleep(1.0 - (now % 1.0) + 0.02)
        elif action == "write":
            target = cwd / event["path"]
            if "replace" in event:
                current = target.read_text(encoding="utf-8")
                old = event["replace"]["old"]
                new = event["replace"]["new"]
                if old not in current:
                    raise RunnerStop(STATE_BLOCKED, f"watch write cannot find {old!r} in {target}")
                target.write_text(current.replace(old, new), encoding="utf-8")
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(event.get("content", ""), encoding="utf-8")
        elif action == "read_document":
            collected.append(read_one())
        else:
            raise RunnerStop(STATE_BLOCKED, f"unsupported watch event: {event}")
    document = "".join(collected)
    deadline = time.monotonic() + timeout
    process.send_signal(signal.SIGINT if stop == "sigint" else signal.SIGTERM)
    try:
        exit_code = process.wait(timeout=max(1.0, deadline - time.monotonic()))
    except subprocess.TimeoutExpired:
        process.kill()
        exit_code = process.wait()
    reader.join(timeout=5)
    rest = ""
    while True:
        try:
            line = pending.get_nowait()
        except queue.Empty:
            break
        if line is None:
            break
        rest += line
    stderr = process.stderr.read() if process.stderr else ""
    if process.stderr:
        process.stderr.close()
    process.stdout.close()
    return {"exit_code": exit_code, "stdout": document + rest, "stderr": stderr}


def run_scenario(
    binary: dict[str, str],
    scenario: dict[str, Any],
    fixture: Path,
    label: str,
    evidence_root: Path,
    candidate_mode: bool = False,
) -> dict[str, Any]:
    timeout = int(scenario.get("timeout_seconds", 30))
    env = run_environment(scenario)
    with tempfile.TemporaryDirectory(prefix=f"hodei-compat-{label}-") as temporary:
        workdir = Path(temporary) / "work"
        prepare_copy(fixture, workdir, scenario, env)
        steps: list[dict[str, Any]] = []
        run_dir = evidence_root / "runs" / label
        if run_dir.exists():
            shutil.rmtree(run_dir)
        run_dir.mkdir(parents=True, exist_ok=True)
        for index, step in enumerate(scenario["steps"], start=1):
            command = [binary["path"], *step["args"]]
            cwd = workdir / step.get("cwd", ".")
            env_for_step = step_environment(env, step, workdir)
            watch = step.get("watch")
            if watch:
                try:
                    observed = run_watch_step(
                        command,
                        cwd,
                        env_for_step,
                        timeout,
                        watch.get("stop", "sigterm"),
                        watch.get("events"),
                    )
                except OSError as error:
                    raise RunnerStop(STATE_BLOCKED, f"could not execute binary: {error}") from error
                exit_code = observed["exit_code"]
                stdout = observed["stdout"]
                stderr = observed["stderr"]
            else:
                try:
                    process = subprocess.run(
                        command,
                        cwd=cwd,
                        env=env_for_step,
                        stdin=subprocess.DEVNULL,
                        capture_output=True,
                        text=True,
                        timeout=timeout,
                    )
                    exit_code = process.returncode
                    stdout = process.stdout
                    stderr = process.stderr
                except subprocess.TimeoutExpired as error:
                    raise RunnerStop(STATE_FAIL, f"step {step['name']} timed out after {timeout}s") from error
                except OSError as error:
                    raise RunnerStop(STATE_BLOCKED, f"could not execute binary: {error}") from error
            if (workdir / ".git").exists():
                status = git_command(
                    ["status", "--short", "--untracked-files=all"], workdir, env_for_step
                ).stdout
            else:
                status = ""
            files = capture_files(workdir)
            directories = capture_directories(workdir)
            raw_texts = capture_raw_texts(workdir)
            raw_files = {
                path: hashlib.sha256(
                    normalize_text(content, scenario, str(workdir.resolve())).encode("utf-8")
                ).hexdigest()
                for path, content in sorted(raw_texts.items())
            }
            symlinks = capture_symlinks(workdir)
            modes = capture_modes(workdir)
            locks = capture_locks(workdir)
            residue = capture_residue(workdir)
            git_observation = capture_git_observation(workdir, scenario, env_for_step)
            steps.append(
                {
                    "step": step["name"],
                    "exit_code": exit_code,
                    "stdout": stdout,
                    "stderr": stderr,
                    "files": files,
                    "raw_files": raw_files,
                    "symlinks": symlinks,
                    "modes": modes,
                    "locks": locks,
                    "residue": residue,
                    "directories": directories,
                    "git_status": status,
                    "git_observation": git_observation,
                }
            )
            step_dir = run_dir / "steps" / f"{index:02d}-{step['name']}"
            step_dir.mkdir(parents=True, exist_ok=True)
            (step_dir / "stdout.txt").write_text(stdout, encoding="utf-8")
            (step_dir / "stderr.txt").write_text(stderr, encoding="utf-8")
            (step_dir / "exit_code.txt").write_text(f"{exit_code}\n", encoding="utf-8")
            (step_dir / "git_status.txt").write_text(status, encoding="utf-8")
            (step_dir / "tree.txt").write_text(
                "\n".join(sorted(files)) + "\n", encoding="utf-8"
            )
            (step_dir / "directories.txt").write_text(
                "\n".join(directories) + "\n", encoding="utf-8"
            )
            (step_dir / "raw_files.txt").write_text(
                "".join(f"{digest}  {path}\n" for path, digest in sorted(raw_files.items())),
                encoding="utf-8",
            )
            (step_dir / "symlinks.txt").write_text(
                ("\n".join(symlinks) + "\n") if symlinks else "", encoding="utf-8"
            )
            (step_dir / "modes.txt").write_text(
                ("\n".join(modes) + "\n") if modes else "", encoding="utf-8"
            )
            (step_dir / "locks.txt").write_text(
                ("\n".join(locks) + "\n") if locks else "", encoding="utf-8"
            )
            (step_dir / "residue.txt").write_text(
                ("\n".join(residue) + "\n") if residue else "", encoding="utf-8"
            )
            (step_dir / "git_observation.json").write_text(
                json.dumps(git_observation, indent=2, sort_keys=True, ensure_ascii=False) + "\n",
                encoding="utf-8",
            )
        evidence = {
            "scenario": scenario_identity(scenario),
            "workdir": str(workdir.resolve()),
            "steps": steps,
        }
        write_json(run_dir / "evidence.json", evidence)
        return evidence


def lines_of(text: str) -> list[str]:
    return text.splitlines()


def compare_channel(
    differences: list[dict[str, str]], location: str, expected: str, actual: str
) -> None:
    expected_lines = lines_of(expected)
    actual_lines = lines_of(actual)
    common = min(len(expected_lines), len(actual_lines))
    for index in range(common):
        if expected_lines[index] != actual_lines[index]:
            differences.append(
                {
                    "location": f"{location}:L{index + 1}",
                    "expected": expected_lines[index],
                    "actual": actual_lines[index],
                }
            )
            return
    if len(expected_lines) != len(actual_lines):
        line_number = common + 1
        differences.append(
            {
                "location": f"{location}:L{line_number}",
                "expected": expected_lines[common] if common < len(expected_lines) else "<missing>",
                "actual": actual_lines[common] if common < len(actual_lines) else "<missing>",
            }
        )


def normalized_evidence(evidence: dict[str, Any], scenario: dict[str, Any]) -> dict[str, Any]:
    workdir = evidence.get("workdir", "")
    steps = []
    for step in evidence["steps"]:
        steps.append(
            {
                "step": step["step"],
                "exit_code": step["exit_code"],
                "stdout": normalize_text(step["stdout"], scenario, workdir),
                "stderr": normalize_text(step["stderr"], scenario, workdir),
                "files": {
                    path: normalize_text(content, scenario, workdir)
                    for path, content in sorted(step["files"].items())
                },
                "raw_files": dict(sorted(step.get("raw_files", {}).items())),
                "symlinks": sorted(step.get("symlinks", [])),
                "modes": sorted(step.get("modes", [])),
                "locks": sorted(step.get("locks", [])),
                "residue": sorted(step.get("residue", [])),
                "directories": sorted(step.get("directories", [])),
                "git_status": normalize_text(step["git_status"], scenario, workdir),
                "git_observation": step.get("git_observation", {"repository": False}),
            }
        )
    return {
        "scenario": evidence["scenario"],
        "workdir": workdir,
        "steps": steps,
    }


def compare_evidence(
    expected: dict[str, Any], actual: dict[str, Any], scenario: dict[str, Any]
) -> dict[str, Any]:
    expected_identity = expected["scenario"]
    actual_identity = actual["scenario"]
    scenario_id = expected_identity["id"]
    if (
        expected_identity["reference_commit"] != actual_identity["reference_commit"]
        or expected_identity["reference_digest"] != actual_identity["reference_digest"]
    ):
        return result_payload(
            scenario_id, STATE_STALE, [], "captured evidence belongs to a different oracle reference"
        )
    differences: list[dict[str, str]] = []
    if len(expected["steps"]) != len(actual["steps"]):
        differences.append(
            {
                "location": "steps",
                "expected": str(len(expected["steps"])),
                "actual": str(len(actual["steps"])),
            }
        )
    for index, (expected_step, actual_step) in enumerate(
        zip(expected["steps"], actual["steps"])
    ):
        prefix = f"step[{index}:{expected_step['step']}]"
        scenario_step = scenario["steps"][index] if index < len(scenario["steps"]) else {}
        channels = set(scenario_step.get("channels", scenario["channels"]))
        if "exit_code" in channels and expected_step["exit_code"] != actual_step["exit_code"]:
            differences.append(
                {
                    "location": f"{prefix}.exit_code",
                    "expected": str(expected_step["exit_code"]),
                    "actual": str(actual_step["exit_code"]),
                }
            )
        if "stdout" in channels:
            compare_channel(differences, f"{prefix}.stdout", expected_step["stdout"], actual_step["stdout"])
        if "stderr" in channels:
            compare_channel(differences, f"{prefix}.stderr", expected_step["stderr"], actual_step["stderr"])
        if "files" in channels:
            expected_files = expected_step["files"]
            actual_files = actual_step["files"]
            for path, expected_content in expected_files.items():
                if path in actual_files:
                    compare_channel(
                        differences,
                        f"{prefix}.files[{path}]",
                        expected_content,
                        actual_files[path],
                    )
                else:
                    differences.append(
                        {
                            "location": f"{prefix}.files[{path}]",
                            "expected": "present",
                            "actual": "missing",
                        }
                    )
            for path in actual_files:
                if path not in expected_files:
                    differences.append(
                        {
                            "location": f"{prefix}.files[{path}]",
                            "expected": "missing",
                            "actual": "present",
                        }
                    )
        if "raw_files" in channels:
            expected_raw = expected_step.get("raw_files", {})
            actual_raw = actual_step.get("raw_files", {})
            lines: list[str] = []
            expected_lines = [
                f"{digest}  {path}" for path, digest in sorted(expected_raw.items())
            ]
            actual_lines = [
                f"{digest}  {path}" for path, digest in sorted(actual_raw.items())
            ]
            compare_channel(
                differences,
                f"{prefix}.raw_files",
                "\n".join(expected_lines),
                "\n".join(actual_lines),
            )
        for observer in ("symlinks", "modes", "locks", "residue"):
            if observer in channels:
                compare_channel(
                    differences,
                    f"{prefix}.{observer}",
                    "\n".join(expected_step.get(observer, [])),
                    "\n".join(actual_step.get(observer, [])),
                )
        if "directories" in channels:
            compare_channel(
                differences,
                f"{prefix}.directories",
                "\n".join(expected_step.get("directories", [])),
                "\n".join(actual_step.get("directories", [])),
            )
        if "git_status" in channels:
            compare_channel(
                differences, f"{prefix}.git_status", expected_step["git_status"], actual_step["git_status"]
            )
        if "git_observation" in channels:
            compare_channel(
                differences,
                f"{prefix}.git_observation",
                json.dumps(
                    expected_step.get("git_observation"),
                    indent=2,
                    sort_keys=True,
                    ensure_ascii=False,
                ),
                json.dumps(
                    actual_step.get("git_observation"),
                    indent=2,
                    sort_keys=True,
                    ensure_ascii=False,
                ),
            )
    if differences:
        return result_payload(scenario_id, STATE_FAIL, differences, None)
    return result_payload(scenario_id, STATE_PASS, [], None)


def result_payload(
    scenario_id: str, outcome: str, differences: list[dict[str, str]], reason: str | None
) -> dict[str, Any]:
    return {
        "scenario": scenario_id,
        "outcome": outcome,
        "differences": differences,
        "reason": reason,
    }


def compare_scenario_evidence(
    expected: dict[str, Any],
    actual: dict[str, Any],
    scenario: dict[str, Any],
) -> dict[str, Any]:
    normalized_expected = normalized_evidence(expected, scenario)
    normalized_actual = normalized_evidence(actual, scenario)
    return compare_evidence(normalized_expected, normalized_actual, scenario)


def resolve_candidate(override: str) -> dict[str, str]:
    path = Path(override)
    if not path.is_file():
        raise RunnerStop(STATE_BLOCKED, f"candidate executable not found: {path}")
    if not os.access(path, os.X_OK):
        raise RunnerStop(STATE_BLOCKED, f"candidate executable is not executable: {path}")
    return {
        "path": str(path.resolve()),
        "sha256": sha256_file(path),
        "runtime": "candidate built executable",
    }


def build_receipt(
    scenario: dict[str, Any],
    oracle: dict[str, str],
    candidate: dict[str, str] | None,
    lock: dict[str, Any],
    commands: list[list[str]],
    evidence_path: Path,
    comparison: dict[str, Any],
    candidate_commands: list[list[str]] | None = None,
) -> dict[str, Any]:
    profile = lock["configuration_profile"]
    return {
        "scenario": scenario_identity(scenario),
        "oracle": oracle,
        "candidate": candidate,
        "host_os": lock["host"]["os"],
        "runtime": {
            "bun": lock["host"]["bun"],
            "node": lock["host"]["node"],
            "oracle_artifact": "official scripts/build.ts compiled executable",
        },
        "configuration_profile": {
            "description": profile["description"],
            "fixture": profile["fixture"],
            "fixture_config_sha256": profile["fixture_config_sha256"],
            "environment": {
                "NO_COLOR": scenario.get("environment", {}).get("NO_COLOR"),
                "TZ": scenario.get("environment", {}).get("TZ"),
                "LC_ALL": scenario.get("environment", {}).get("LC_ALL"),
                "BACKLOG_CWD": "unset",
            },
        },
        "commands": commands,
        "candidate_commands": candidate_commands,
        "normalizations": scenario["normalizations"],
        "channels": scenario["channels"],
        "step_channels": {
            step["name"]: step["channels"]
            for step in scenario["steps"]
            if "channels" in step
        },
        "evidence_path": str(evidence_path),
        "outcome": comparison["outcome"],
        "reason": comparison["reason"],
        "differences": comparison["differences"],
    }


def evaluate(
    lock_path: Path,
    scenario_path: Path,
    oracle_override: str | None,
    output: Path,
    skip_execution: bool,
    candidate_override: str | None = None,
) -> dict[str, Any]:
    lock = load_toml(lock_path)
    scenario = load_json(scenario_path)
    scenario_id = scenario["id"]
    target = output / scenario_id
    if target.exists():
        shutil.rmtree(target)
    target.mkdir(parents=True, exist_ok=True)
    commands = [
        ["oracle", *step["args"]] for step in scenario["steps"]
    ]
    oracle_for_receipt = {
        "path": oracle_override or lock["executable"]["path"],
        "sha256": "not-resolved",
        "runtime": f"bun {lock['host']['bun']} embedded",
    }
    candidate_for_receipt = None
    candidate_commands = None
    try:
        check_reference(scenario, lock)
        check_fixture_profile(scenario, lock)
        if skip_execution:
            raise RunnerStop(STATE_NOT_RUN, "execution skipped by request; no claim is made")
        oracle = resolve_oracle(lock, oracle_override)
        oracle_for_receipt = oracle
        commands = [[oracle["path"], *step["args"]] for step in scenario["steps"]]
        fixture = REPO_ROOT / scenario["fixture"]
        if candidate_override:
            candidate = resolve_candidate(candidate_override)
            candidate_for_receipt = candidate
            candidate_commands = [
                [candidate["path"], *step["args"]] for step in scenario["steps"]
            ]
            evidence_a = run_scenario(oracle, scenario, fixture, "oracle-a", target)
            evidence_b = run_scenario(
                candidate, scenario, fixture, "candidate", target, candidate_mode=True
            )
        else:
            evidence_a = run_scenario(oracle, scenario, fixture, "oracle-a", target)
            evidence_b = run_scenario(oracle, scenario, fixture, "oracle-b", target)
        comparison = compare_scenario_evidence(evidence_a, evidence_b, scenario)
    except RunnerStop as stop:
        comparison = result_payload(scenario_id, stop.outcome, [], stop.reason)
        write_json(target / "comparison.json", comparison)
        receipt = build_receipt(
            scenario,
            oracle_for_receipt,
            candidate_for_receipt,
            lock,
            commands,
            target,
            comparison,
            candidate_commands,
        )
        write_json(target / "receipt.json", receipt)
        return receipt
    write_json(target / "comparison.json", comparison)
    receipt = build_receipt(
        scenario,
        oracle,
        candidate_for_receipt,
        lock,
        commands,
        target,
        comparison,
        candidate_commands,
    )
    write_json(target / "receipt.json", receipt)
    return receipt


def mutate_evidence(evidence: dict[str, Any], kind: str) -> dict[str, Any]:
    mutated = json.loads(json.dumps(evidence))
    if kind == "output-id":
        mutated["steps"][0]["stdout"] = mutated["steps"][0]["stdout"].replace("TASK-1", "TASK-99")
    elif kind == "order":
        lines = mutated["steps"][0]["stdout"].splitlines(keepends=True)
        if len(lines) > 1:
            lines[0], lines[1] = lines[1], lines[0]
        mutated["steps"][0]["stdout"] = "".join(lines)
    elif kind == "file-field":
        task_path = next(
            path for path in mutated["steps"][-1]["files"] if path.startswith("backlog/tasks/task-")
        )
        content = mutated["steps"][-1]["files"][task_path]
        mutated["steps"][-1]["files"][task_path] = content.replace(
            "status: In Progress", "status: Done"
        )
    elif kind == "stderr":
        mutated["steps"][0]["stderr"] = "error: synthetic message mismatch\n"
    elif kind == "exit":
        mutated["steps"][0]["exit_code"] = 1
    else:
        raise ValueError(f"unknown mutation kind: {kind}")
    return mutated


def self_test(lock_path: Path, scenario_path: Path, output: Path) -> int:
    lock = load_toml(lock_path)
    scenario = load_json(scenario_path)
    checks: list[dict[str, Any]] = []

    def record(name: str, expected: str, result: dict[str, Any], expect_diff: str | None = None) -> None:
        ok = result["outcome"] == expected
        locations = [diff["location"] for diff in result.get("differences", [])]
        if expect_diff and not any(expect_diff in location for location in locations):
            ok = False
        checks.append(
            {
                "name": name,
                "expected_outcome": expected,
                "actual_outcome": result["outcome"],
                "pass": ok,
                "locations": locations,
                "reason": result.get("reason"),
            }
        )

    baseline = evaluate(lock_path, scenario_path, None, output / "baseline", False)
    write_json(output / "baseline" / "receipt.json", baseline)
    record("oracle-vs-oracle", STATE_PASS, baseline)

    fixture = REPO_ROOT / scenario["fixture"]
    oracle = resolve_oracle(lock, None)
    evidence_root = output / "mutants"
    evidence_a = run_scenario(oracle, scenario, fixture, "oracle-a", evidence_root)
    for kind, expect_fragment in [
        ("output-id", ".stdout:"),
        ("order", ".stdout:L1"),
        ("file-field", ".files["),
        ("stderr", ".stderr:L1"),
        ("exit", ".exit_code"),
    ]:
        mutated = mutate_evidence(evidence_a, kind)
        result = compare_scenario_evidence(evidence_a, mutated, scenario)
        record(f"mutant-{kind}", STATE_FAIL, result, expect_fragment)

    stale_scenario = json.loads(json.dumps(scenario))
    stale_scenario["reference"]["commit"] = "0000000000000000000000000000000000000000"
    stale_path = output / "stale-scenario.json"
    write_json(stale_path, stale_scenario)
    stale_receipt = evaluate(lock_path, stale_path, None, output / "stale", False)
    record("reference-mismatch", STATE_STALE, stale_receipt)

    blocked_receipt = evaluate(
        lock_path, scenario_path, "/nonexistent/backlog-oracle", output / "blocked", False
    )
    record("missing-executable", STATE_BLOCKED, blocked_receipt)

    not_run_receipt = evaluate(lock_path, scenario_path, None, output / "not-run", True)
    record("skip-execution", STATE_NOT_RUN, not_run_receipt)

    summary = {
        "schema": "hodei-boards/compat-self-test@1",
        "scenario": scenario["id"],
        "reference_commit": scenario["reference"]["commit"],
        "all_pass": all(check["pass"] for check in checks),
        "checks": checks,
    }
    write_json(output / "summary.json", summary)
    print(json.dumps(summary, indent=2, ensure_ascii=False))
    return 0 if summary["all_pass"] else 1


def compare_mode(args: argparse.Namespace) -> int:
    scenario = load_json(Path(args.scenario))
    expected = load_json(Path(args.expected))
    actual = load_json(Path(args.actual))
    comparison = compare_scenario_evidence(expected, actual, scenario)
    print(json.dumps(comparison, indent=2, ensure_ascii=False))
    return 0 if comparison["outcome"] == STATE_PASS else 1


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "mode",
        choices=["oracle-selfcheck", "self-test", "compare"],
        nargs="?",
        default="oracle-selfcheck",
    )
    parser.add_argument("--lock", default=str(DEFAULT_LOCK))
    parser.add_argument("--scenario", default=str(DEFAULT_SCENARIO))
    parser.add_argument("--oracle-bin", default=None)
    parser.add_argument("--candidate-bin", default=None)
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    parser.add_argument("--expected")
    parser.add_argument("--actual")
    parser.add_argument("--skip-execution", action="store_true")
    return parser


def main() -> int:
    parser = build_parser()
    args = parser.parse_args()
    lock_path = Path(args.lock)
    scenario_path = Path(args.scenario)
    output = Path(args.output)
    try:
        if args.mode == "compare":
            if not args.expected or not args.actual:
                parser.error("compare requires --expected and --actual evidence JSON files")
            return compare_mode(args)
        if args.mode == "self-test":
            return self_test(lock_path, scenario_path, output)
        receipt = evaluate(
            lock_path,
            scenario_path,
            args.oracle_bin,
            output,
            args.skip_execution,
            args.candidate_bin,
        )
        print(json.dumps(receipt, indent=2, ensure_ascii=False))
        return 0 if receipt["outcome"] == STATE_PASS else 1
    except RunnerStop as stop:
        print(json.dumps({"outcome": stop.outcome, "reason": stop.reason}, ensure_ascii=False))
        return 1


if __name__ == "__main__":
    sys.exit(main())
