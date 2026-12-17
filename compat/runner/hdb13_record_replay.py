#!/usr/bin/env python3
"""Reproducible HDB-13 (PAR-08) record/replay receipt with the pinned tool.

Runs the instrument named by AC7 (rust-anything app record / app replay) over
the PAR-08 cases inside ephemeral Git repositories and aggregates, per case,
the Git effects that the instrument's regular-file capture cannot prove:
HEAD, refs, index, working tree, hooks and worktrees.

The receipt states, per case, what the instrument says (original against
original, candidate against oracle) and what the Git channel observes. The
original-against-original replay only characterizes the recorded original: it
never credits Rust progress on its own.

The instrument records a finite CLI. It does not validate the sequence of the
watch stream, the termination signals or the closure of the pipe: that
evidence belongs to the persistent driver of the audited case.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

RUNNER_DIR = Path(__file__).resolve().parent
REPO_ROOT = RUNNER_DIR.parents[1]
sys.path.insert(0, str(RUNNER_DIR))

import run_compat  # noqa: E402

INPUTS = REPO_ROOT / "compat" / "pilot" / "par08-app-inputs.jsonl"
VERSIONED_CASES = REPO_ROOT / "compat" / "pilot" / "par08-recorded"
VERSIONED_RECORD = REPO_ROOT / "compat" / "pilot" / "par08-record.json"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-13" / "app-record-replay.json"
LOCK = REPO_ROOT / "compat" / "locks" / "rust-anything.lock"

TIMESTAMP_PATTERN = (
    r"\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2}(?:[.,]\d+)?)?"
    r"(?:Z|[+-]\d{2}:?\d{2})?)?\b"
)

INSTRUMENT_SCOPE = {
    "proves": [
        "La salida de la CLI finita de PAR-08 (el documento de 'task list --json' y el error de 'task view' de una tarea que solo existe en otra rama) coincide con la del original grabado.",
        "Los efectos Git observados por caso (HEAD, refs, index, working tree, hooks y worktrees) son los mismos en el original y en el candidato.",
    ],
    "does_not_prove": [
        "La secuencia del stream de '--watch': el instrumento graba una CLI que termina, y el stream no termina por si solo.",
        "Los codigos de salida 130 y 143 de SIGINT y SIGTERM, ni el cierre por pipe cerrado: eso lo acredita el driver persistente del caso auditado.",
        "La resolucion de precedencia, identidad o ciclo de vida de la vista de ramas, la frontera de ficheros (completed, drafts, prefijo configurado), la ventana invalida, la reconstruccion del indice de ramas ni la reconciliacion: esas superficies las cubren los escenarios y el caso auditado ra2_05.",
    ],
}


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def find_workspace_root(start: Path) -> Path:
    for candidate in [start, *start.parents]:
        if (candidate / "lab" / "rust-anything").is_dir():
            return candidate
    return start


def pinned_commit() -> str:
    """The tool identity fixed by the lock, not by the host.

    The lock is not valid TOML (its values are unquoted), so the commit is
    read with the pattern the lock itself uses.
    """
    text = LOCK.read_text(encoding="utf-8")
    match = re.search(r"^commit\s*=\s*\"?([0-9a-f]{40})\"?\s*$", text, re.MULTILINE)
    return match.group(1) if match else ""


def resolve_tool(override: str | None) -> Path:
    """The pinned tool binary: explicit path, environment, PATH or lab build."""
    if override:
        return Path(override)
    env_path = os.environ.get("RUST_ANYTHING_BIN")
    if env_path:
        return Path(env_path)
    which = shutil.which("rust-anything")
    if which:
        return Path(which)
    fallback = Path("/var/mnt/DiscoChino2-fast/cargo-targets-lab-ra/release/rust-anything")
    return fallback if fallback.is_file() else Path(which or "")


def git_env() -> dict[str, str]:
    """The environment both sides run in.

    The host installs a policy shim named git that installs a commit-msg hook
    enforcing Conventional Commits; GIT_CONFIG_GLOBAL=/dev/null keeps that
    machine policy out of the recording so both sides answer for the pinned
    snapshot and the candidate alone.
    """
    env = dict(os.environ)
    env.pop("BACKLOG_CWD", None)
    env.update(
        {
            "NO_COLOR": "1",
            "TZ": "UTC",
            "LC_ALL": "C.UTF-8",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_TERMINAL_PROMPT": "0",
        }
    )
    return env


def normalize(text: str, root: str) -> str:
    normalized = text.replace(root, "<WORKDIR>")
    return re.sub(TIMESTAMP_PATTERN, "<TIMESTAMP>", normalized)


def git_observation(workdir: Path, root: str, env: dict[str, str]) -> dict[str, Any]:
    """HEAD, refs, index, working tree, hooks and worktrees of one case.

    Commits are identified by subject and name-status, the index by content
    digests after the declared normalizations, and worktrees by their paths
    normalized through the ephemeral root.
    """
    def run(args: list[str], cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["git", "-c", "commit.gpgsign=false", *args],
            cwd=cwd or workdir,
            env=env,
            capture_output=True,
            text=True,
        )

    if run(["rev-parse", "--git-dir"]).returncode != 0:
        return {"repository": False}
    common = run(["rev-parse", "--git-common-dir"]).stdout.strip()
    git_dir = Path(common) if os.path.isabs(common) else workdir / common
    head = run(["symbolic-ref", "--short", "-q", "HEAD"]).stdout.strip() or "detached"
    refs: dict[str, list[dict[str, Any]]] = {}
    for ref in [
        line.strip()
        for line in run(["for-each-ref", "--sort=refname", "--format=%(refname)"]).stdout.splitlines()
        if line.strip()
    ]:
        log = run(["log", "--reverse", "--no-renames", "--format=commit:%s", "--name-status", ref])
        entries: list[dict[str, Any]] = []
        current: dict[str, Any] | None = None
        for line in log.stdout.splitlines():
            if line.startswith("commit:"):
                if current is not None:
                    entries.append(current)
                current = {"subject": normalize(line[len("commit:") :], root), "changes": []}
            elif line.strip() and current is not None:
                parts = line.split("\t")
                current["changes"].append(
                    "\t".join([parts[0], *[normalize(part, root) for part in parts[1:]]])
                )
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
            content = normalize(blob_proc.stdout, root) if blob_proc.returncode == 0 else "<unreadable>"
            digest = hashlib.sha256(content.encode("utf-8")).hexdigest()
            index_entries.append(f"{mode} {stage} {normalize(path, root)} {digest}")
    status = run(["status", "--porcelain"])
    working_tree = [normalize(line, root) for line in status.stdout.splitlines() if line.strip()]
    worktrees = [
        normalize(line, root)
        for line in run(["worktree", "list", "--porcelain"]).stdout.splitlines()
        if not line.startswith("HEAD ")
    ]
    hooks: list[str] = []
    hooks_dir = Path(git_dir) / "hooks"
    if hooks_dir.is_dir():
        for hook in sorted(hooks_dir.iterdir()):
            if hook.is_file() and not hook.name.endswith(".sample"):
                content = normalize(hook.read_text(encoding="utf-8", errors="replace"), root)
                digest = hashlib.sha256(content.encode("utf-8")).hexdigest()
                hooks.append(f"{hook.name} {hook.stat().st_mode & 0o777:04o} {digest}")
    return {
        "repository": True,
        "head": head,
        "refs": refs,
        "index": sorted(index_entries),
        "working_tree": working_tree,
        "worktrees": worktrees,
        "hooks": hooks,
    }


def run_side(case: dict[str, Any], command: list[str], lab: Path) -> dict[str, Any]:
    """Runs one case in its own ephemeral Git repository and observes it."""
    env = git_env()
    with tempfile.TemporaryDirectory(prefix="hodei-hdb13-ra2-") as temporary:
        root = Path(temporary)
        work = root / "cwd"
        work.mkdir()
        shutil.copytree(lab / "backlog", work / "backlog")
        for relative, text in case.get("files", {}).items():
            target = work / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(text, encoding="utf-8")
        seed = subprocess.run(
            ["bash", str(lab / "seed.sh")], cwd=work, env=env, capture_output=True, text=True
        )
        if seed.returncode != 0:
            return {"error": f"seed failed: {seed.stderr.strip()[:200]}"}
        case_env = dict(env)
        case_env.update({key: str(value) for key, value in case.get("env", {}).items()})
        observed = work
        override = str(case.get("env", {}).get("BACKLOG_CWD", ""))
        if override:
            candidate_dir = (work / override).resolve()
            if candidate_dir.is_dir():
                observed = candidate_dir
        process = subprocess.run(
            command,
            cwd=work,
            env=case_env,
            capture_output=True,
            text=True,
            timeout=120,
        )
        observation = git_observation(observed, str(root), env)
        return {
            "exit_code": process.returncode,
            "stdout": normalize(process.stdout, str(root)),
            "stderr": normalize(process.stderr, str(root)),
            "git": observation,
        }


def case_files(corpus: Path, case: str) -> list[Path]:
    """The files and folders the instrument published for one case."""
    return sorted(path for path in corpus.glob(f"{case}.*"))


def replay(tool: str, lab: Path, case: str, build: list[str] | None) -> dict[str, Any]:
    command = [tool, "app", "replay", str(lab), "--case", case, "--json"]
    if build:
        command += ["--build", *build]
    process = subprocess.run(command, env=git_env(), capture_output=True, text=True, timeout=600)
    try:
        report = json.loads(process.stdout)
    except json.JSONDecodeError:
        return {
            "command": command,
            "exit_code": process.returncode,
            "passed": 0,
            "total": 0,
            "failures": [],
            "stderr": (process.stderr or process.stdout)[:500],
        }
    return {
        "command": command,
        "exit_code": process.returncode,
        "passed": report.get("passed", 0),
        "total": report.get("total", 0),
        "skipped": report.get("skipped", 0),
        "failures": report.get("failures", []),
        "stderr": "",
    }


def classify(
    original_replay: dict[str, Any],
    candidate_replay: dict[str, Any],
    original_effects: dict[str, Any],
    candidate_effects: dict[str, Any],
) -> tuple[str, str]:
    if original_replay["total"] == 0 and candidate_replay["total"] == 0:
        return "NOT_RUN", "the instrument replayed no case on this side"
    if candidate_replay["total"] == 0:
        return "BLOCKED", candidate_replay.get("stderr", "the candidate replay produced no case")
    if original_effects.get("error") or candidate_effects.get("error"):
        return "BLOCKED", "the ephemeral repository of the case could not be prepared"
    instrument_ok = candidate_replay["passed"] == candidate_replay["total"]
    git_ok = original_effects.get("git") == candidate_effects.get("git")
    if instrument_ok and git_ok:
        return "PASS", "the candidate replayed the case as the original and observed the same Git effects"
    reasons: list[str] = []
    if not instrument_ok:
        reasons.append(
            f"the candidate replay failed {candidate_replay['total'] - candidate_replay['passed']} of {candidate_replay['total']} comparisons"
        )
    if not git_ok:
        reasons.append("the observed Git effects differ from the original")
    return "FAIL", "; ".join(reasons)


def main() -> int:
    workspace = find_workspace_root(REPO_ROOT)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tool", default=os.environ.get("HDB13_RA_TOOL", ""))
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--lab", default=str(workspace / "lab" / "ra-hdb13"))
    parser.add_argument("--inputs", default=str(INPUTS))
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    parser.add_argument("--record", action="store_true", help="run app record before the replays")
    args = parser.parse_args()

    tool = str(resolve_tool(args.tool))
    lab = Path(args.lab).resolve()
    candidate = Path(args.candidate_bin).resolve()
    inputs_path = Path(args.inputs).resolve()
    cases = [json.loads(line) for line in inputs_path.read_text(encoding="utf-8").splitlines() if line.strip()]

    if args.record:
        record_command = [
            tool, "app", "record", str(lab),
            "--inputs", str(inputs_path),
            "--fresh", "backlog",
            "--db-reset", "seed.sh",
            "--name", "backlog",
            "--no-traps",
            "--normalize", "timestamps",
            "--normalize", "sandbox=rust-anything-app-run-[0-9]+-[0-9]+",
            "--json",
            "--", "bun", "src/cli.ts",
        ]
        record_process = subprocess.run(record_command, capture_output=True, text=True, timeout=3600)
        report = json.loads(record_process.stdout)
        VERSIONED_RECORD.parent.mkdir(parents=True, exist_ok=True)
        VERSIONED_RECORD.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        corpus = lab / "rust" / "app-cases"
        if VERSIONED_CASES.exists():
            shutil.rmtree(VERSIONED_CASES)
        VERSIONED_CASES.mkdir(parents=True)
        for case in cases:
            for source in case_files(corpus, case["name"]):
                if source.is_dir():
                    shutil.copytree(source, VERSIONED_CASES / source.name)
                else:
                    shutil.copy2(source, VERSIONED_CASES / source.name)

    corpus = lab / "rust" / "app-cases"
    record_report = json.loads(VERSIONED_RECORD.read_text(encoding="utf-8"))

    original_replays: list[dict[str, Any]] = []
    candidate_replays: list[dict[str, Any]] = []
    effects: list[dict[str, Any]] = []
    for case in cases:
        name = case["name"]
        original_replay = replay(tool, lab, name, None)
        candidate_replay = replay(tool, lab, name, [str(candidate)])
        original_effects = run_side(case, ["bun", str(lab / "src" / "cli.ts"), *case["args"]], lab)
        candidate_effects = run_side(case, [str(candidate), *case["args"]], lab)
        classification, reason = classify(original_replay, candidate_replay, original_effects, candidate_effects)
        original_replays.append({"name": name, **original_replay})
        candidate_replays.append({"name": name, **candidate_replay})
        effects.append(
            {
                "name": name,
                "classification": classification,
                "reason": reason,
                "original": original_effects,
                "candidate": candidate_effects,
                "git_effects_match": original_effects.get("git") == candidate_effects.get("git"),
            }
        )

    candidate_version = subprocess.run(
        [str(candidate), "--version"], capture_output=True, text=True
    ).stdout.strip()
    tool_version = subprocess.run([tool, "--version"], capture_output=True, text=True).stdout.strip()

    original_passed = sum(1 for case in original_replays if case["passed"] == case["total"] and case["total"])
    candidate_passed = sum(1 for case in candidate_replays if case["passed"] == case["total"] and case["total"])
    classifications: dict[str, int] = {}
    for entry in effects:
        classifications[entry["classification"]] = classifications.get(entry["classification"], 0) + 1

    receipt = {
        "schema": "hodei-boards/hdb13-app@1",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": {
            "head": subprocess.run(
                ["git", "rev-parse", "HEAD"], cwd=REPO_ROOT, capture_output=True, text=True
            ).stdout.strip(),
            "dirty": bool(
                subprocess.run(
                    ["git", "status", "--porcelain"], cwd=REPO_ROOT, capture_output=True, text=True
                ).stdout.strip()
            ),
        },
        "tool": {
            "name": "rust-anything",
            "pinned_commit": pinned_commit(),
            "path": str(tool),
            "sha256": sha256_file(Path(tool)),
            "version": tool_version,
            "checkout": str(workspace / "lab" / "rust-anything"),
        },
        "candidate": {
            "path": str(candidate),
            "sha256": sha256_file(candidate),
            "version": candidate_version,
        },
        "lab": str(lab),
        "corpus": str(corpus),
        "instrument_scope": INSTRUMENT_SCOPE,
        "inputs": {
            "path": str(inputs_path.relative_to(REPO_ROOT)),
            "sha256": sha256_file(inputs_path),
            "count": len(cases),
            "cases": [case["name"] for case in cases],
        },
        "record": {
            "command": [
                "rust-anything", "app", "record", "<lab>",
                "--inputs", "compat/pilot/par08-app-inputs.jsonl",
                "--fresh", "backlog",
                "--db-reset", "seed.sh",
                "--name", "backlog",
                "--no-traps",
                "--normalize", "timestamps",
                "--normalize", "sandbox=rust-anything-app-run-[0-9]+-[0-9]+",
                "--json",
                "--", "bun", "src/cli.ts",
            ],
            "receipt": str(VERSIONED_RECORD.relative_to(REPO_ROOT)),
            "versioned_cases": str(VERSIONED_CASES.relative_to(REPO_ROOT)),
            "reported": {
                "cases": record_report.get("cases", 0),
                "examples": record_report.get("examples", 0),
                "inputs": record_report.get("inputs", 0),
                "traps": record_report.get("traps", 0),
                "noisy": record_report.get("noisy", []),
                "unstable": record_report.get("unstable", []),
                "timed_out": record_report.get("timed_out", []),
                "recorded": len(record_report.get("recorded", [])),
            },
            "corpus_cases": len(list(corpus.glob("*.toml"))),
            "corpus_examples": record_report.get("examples", 0),
            "versioned_files": len(list(VERSIONED_CASES.glob("*"))) if VERSIONED_CASES.exists() else 0,
            "versioned_cases": sorted(
                path.name.split(".")[0] for path in VERSIONED_CASES.glob("*.toml")
            ) if VERSIONED_CASES.exists() else [],
            "ephemeral_repository": "seed.sh initializes a Git repository per case in a temporary directory with a separate Git directory outside the compared working tree, and leaves a task in another branch; the regular-file capture never depends on Git objects, refs or index.",
        },
        "checks": {
            "corpus_contains_input_cases": all(
                (corpus / f"{case['name']}.toml").is_file() for case in cases
            ),
            "versioned_copies_match_lab": all(
                (VERSIONED_CASES / source.name).is_dir()
                if source.is_dir()
                else (VERSIONED_CASES / source.name).is_file()
                and sha256_file(VERSIONED_CASES / source.name) == sha256_file(source)
                for case in cases
                for source in case_files(corpus, case["name"])
            ),
            "original_vs_original_all_passed": original_passed == len(cases),
            "candidate_vs_oracle_all_passed": candidate_passed == len(cases),
            "git_effects_match_all_cases": all(entry["git_effects_match"] for entry in effects),
        },
        "original_vs_original": {
            "cases": original_replays,
            "passed": original_passed,
            "total": len(cases),
            "note": "El replay contra el original solo caracteriza al original grabado: no acredita avance Rust.",
        },
        "candidate_vs_oracle": {
            "cases": candidate_replays,
            "passed": candidate_passed,
            "total": len(cases),
        },
        "git_effects": {
            "channel": "HEAD, refs, index, working tree, hooks y worktrees observados por caso en el repositorio Git efimero del caso",
            "cases": effects,
            "classifications": classifications,
        },
        "classification": {
            "cases": {entry["name"]: entry["classification"] for entry in effects},
            "reasons": {entry["name"]: entry["reason"] for entry in effects},
        },
        "outcome": "PASS" if all(entry["classification"] == "PASS" for entry in effects) else "FAIL",
        "reason": None,
        "limitations": [
            "El replay original-contra-original caracteriza el original grabado y no acredita avance Rust: solo el replay contra el candidato Rust exacto aporta esa evidencia.",
            "La captura de archivos regulares de rust-anything no se presenta como prueba de HEAD, refs, index, working tree, hooks ni worktrees: esos efectos se observan por el canal git_effects, caso a caso.",
            "El canal git_effects se observa en una tercera ejecucion del caso, con el mismo seed.sh y el mismo entorno que la grabacion, y no en la sesion efimera del propio replay.",
            "El instrumento graba una CLI finita: el stream de '--watch', los codigos 130 y 143, el cierre por pipe y las invariantes de la vista de ramas (identidad, ciclo de vida, prefijo y ventana invalida) quedan fuera de su alcance y los acreditan el driver persistente y los casos auditados.",
        ],
    }
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps({"outcome": receipt["outcome"], "cases": len(cases), "classifications": classifications}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
