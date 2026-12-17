#!/usr/bin/env python3
"""RA2-01 app record/replay evidence runner for HDB-6 (PAR-04).

Verifies that the recorded PAR-04 input corpus exists in the rust-anything lab
and that its versioned copies in compat/pilot/par04-recorded match, then
replays every PAR-04 case twice with rust-anything app replay:

- original-vs-original (no --build): re-executes the recorded Bun oracle;
  this validates the corpus but is not counted as Rust progress.
- candidate-vs-oracle (--build <candidate>): compares the Rust candidate
  against the recorded oracle for stdout, stderr, exit code, checks, indices
  and partial-failure batch semantics.

The replay cases cover checklist operations and missing/invalid index errors,
replace preserving checks, section replace/append and clear, comment author
and delimiter/marker rejections, marker-line rejection, legacy migration,
batch partial resolution and partial update, batch all-not-found, per-task
and no-field rejections, dedup and plain output.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-6" / "app-record-replay.json"
INPUTS = REPO_ROOT / "compat" / "pilot" / "par04-app-inputs.jsonl"
RECORD_RECEIPT = REPO_ROOT / "compat" / "pilot" / "par04-record.json"
RECORDED_COPIES = REPO_ROOT / "compat" / "pilot" / "par04-recorded"
PINNED_TOOL_COMMIT = "c77173a8d7ab8f6f4a7d6ea6ce8ea1abfae3ede9"
RECORD_COMMAND = [
    "rust-anything",
    "app",
    "record",
    "<lab>",
    "--inputs",
    "compat/pilot/par04-app-inputs.jsonl",
    "--fresh",
    "backlog",
    "--fresh",
    "AGENTS.md",
    "--name",
    "backlog",
    "--no-traps",
    "--normalize",
    "timestamps",
    "--json",
    "--",
    "bun",
    "src/cli.ts",
]


def git_state() -> dict[str, Any]:
    try:
        head = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        status = subprocess.run(
            ["git", "status", "--porcelain", "--untracked-files=normal"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        return {"head": head, "dirty": bool(status)}
    except Exception as exc:  # pragma: no cover - lab attribution only
        return {"error": str(exc)}


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def workspace_root() -> Path:
    for candidate in [REPO_ROOT, *REPO_ROOT.parents]:
        if (candidate / "lab" / "backlog-md-oracle").exists():
            return candidate
    return REPO_ROOT.parent


def resolve_tool(override: str | None) -> Path | None:
    if override:
        return Path(override)
    env_path = os.environ.get("RUST_ANYTHING_BIN")
    if env_path:
        return Path(env_path)
    which = shutil.which("rust-anything")
    if which:
        return Path(which)
    fallback = workspace_root() / ".." / "cargo-targets-lab-ra" / "release" / "rust-anything"
    if fallback.is_file():
        return fallback.resolve()
    default_fast = Path("/var/mnt/DiscoChino2-fast/cargo-targets-lab-ra/release/rust-anything")
    return default_fast if default_fast.is_file() else None


def load_inputs() -> list[dict[str, Any]]:
    entries = []
    for line in INPUTS.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line:
            continue
        entries.append(json.loads(line))
    return entries


def recorded_case_files(case: str) -> list[str]:
    suffixes = [".stdout", ".stderr", ".toml"]
    files = [f"{case}{suffix}" for suffix in suffixes]
    if (RECORDED_COPIES / f"{case}.out").exists():
        files.append(f"{case}.out")
    return files


def replay(
    tool: Path, lab: Path, case: str, build: str | None
) -> dict[str, Any]:
    command = [str(tool), "app", "replay", str(lab), "--case", case, "--json"]
    if build:
        command[4:4] = ["--build", build]
    env = dict(os.environ)
    env.pop("BACKLOG_CWD", None)
    completed = subprocess.run(
        command,
        cwd=lab,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=120,
    )
    payload: dict[str, Any] | None = None
    try:
        payload = json.loads(completed.stdout)
    except json.JSONDecodeError:
        payload = None
    return {
        "command": command,
        "exit_code": completed.returncode,
        "result": payload,
        "stderr": completed.stderr.strip(),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", default=os.environ.get("HODEI_CANDIDATE_BIN"))
    parser.add_argument("--rust-anything", default=None)
    parser.add_argument("--lab", default=None)
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    args = parser.parse_args()
    if not args.candidate_bin:
        print("--candidate-bin or HODEI_CANDIDATE_BIN is required", file=sys.stderr)
        return 2
    candidate = args.candidate_bin
    output = Path(args.output)
    lab = Path(args.lab) if args.lab else workspace_root() / "lab" / "ra-hdb6"
    corpus = lab / "rust" / "app-cases"
    tool = resolve_tool(args.rust_anything)
    inputs = load_inputs()
    receipt: dict[str, Any] = {
        "schema": "hodei-boards/par04-app@1",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": git_state(),
        "tool": {
            "name": "rust-anything",
            "pinned_commit": PINNED_TOOL_COMMIT,
            "path": str(tool) if tool else None,
            "sha256": sha256_file(tool) if tool and tool.is_file() else None,
        },
        "candidate": {
            "path": candidate,
            "sha256": sha256_file(Path(candidate)) if Path(candidate).is_file() else None,
        },
        "lab": str(lab),
        "corpus": str(corpus),
        "inputs": {
            "path": "compat/pilot/par04-app-inputs.jsonl",
            "sha256": sha256_file(INPUTS),
            "count": len(inputs),
            "cases": [entry["name"] for entry in inputs],
        },
        "record": {
            "command": RECORD_COMMAND,
            "receipt": "compat/pilot/par04-record.json",
            "versioned_cases": "compat/pilot/par04-recorded",
        },
        "checks": {},
        "original_vs_original": {"cases": [], "passed": 0, "total": 0},
        "candidate_vs_oracle": {"cases": [], "passed": 0, "total": 0},
        "outcome": "BLOCKED",
        "reason": None,
    }

    missing = []
    if tool is None or not tool.is_file():
        missing.append(f"rust-anything executable not found: {tool}")
    if not Path(candidate).is_file():
        missing.append(f"candidate executable not found: {candidate}")
    if not lab.is_dir():
        missing.append(f"lab directory not found: {lab}")
    if not corpus.is_dir():
        missing.append(f"recorded corpus not found: {corpus}")
    if not RECORD_RECEIPT.is_file():
        missing.append(f"record receipt not found: {RECORD_RECEIPT}")
    if missing:
        receipt["reason"] = "; ".join(missing)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(json.dumps(receipt, indent=2, ensure_ascii=False))
        return 1

    tool_version = subprocess.run(
        [str(tool), "--version"], cwd=lab, capture_output=True, text=True
    ).stdout.strip()
    receipt["tool"]["version"] = tool_version
    candidate_version = subprocess.run(
        [candidate, "--version"], cwd=REPO_ROOT, capture_output=True, text=True
    ).stdout.strip()
    receipt["candidate"]["version"] = candidate_version
    try:
        record_receipt = json.loads(RECORD_RECEIPT.read_text(encoding="utf-8"))
        receipt["record"]["reported"] = {
            "cases": record_receipt.get("cases"),
            "examples": record_receipt.get("examples"),
            "inputs": record_receipt.get("inputs"),
            "traps": record_receipt.get("traps"),
            "noisy": record_receipt.get("noisy"),
            "unstable": record_receipt.get("unstable"),
            "timed_out": record_receipt.get("timed_out"),
            "recorded": len(record_receipt.get("recorded", [])),
        }
    except Exception:
        receipt["record"]["reported"] = None

    corpus_cases = sorted(path.stem for path in corpus.glob("*.toml"))
    receipt["record"]["corpus_cases"] = len(corpus_cases)
    receipt["record"]["corpus_examples"] = len(corpus_cases) - len(inputs)
    missing_cases = [entry["name"] for entry in inputs if entry["name"] not in corpus_cases]
    versioned_mismatches = []
    versioned_files = 0
    def compare_path(versioned: Path, lab_path: Path, label: str) -> None:
        nonlocal versioned_files
        if not versioned.exists():
            versioned_mismatches.append(f"missing versioned copy: {label}")
            return
        if not lab_path.exists():
            versioned_mismatches.append(f"missing lab file: {label}")
            return
        if versioned.is_dir():
            for file_path in sorted(versioned.rglob("*")):
                if not file_path.is_file():
                    continue
                rel = file_path.relative_to(versioned)
                versioned_files += 1
                lab_file = lab_path / rel
                if not lab_file.is_file():
                    versioned_mismatches.append(f"missing lab file: {label}/{rel}")
                elif sha256_file(file_path) != sha256_file(lab_file):
                    versioned_mismatches.append(f"digest mismatch: {label}/{rel}")
            return
        versioned_files += 1
        if not lab_path.is_file() or sha256_file(versioned) != sha256_file(lab_path):
            versioned_mismatches.append(f"digest mismatch: {label}")

    for entry in inputs:
        name = entry["name"]
        for filename in recorded_case_files(name):
            compare_path(RECORDED_COPIES / filename, corpus / filename, filename)
    receipt["record"]["versioned_files"] = versioned_files
    receipt["checks"]["corpus_contains_input_cases"] = not missing_cases
    receipt["checks"]["versioned_copies_match_lab"] = not versioned_mismatches
    if missing_cases:
        receipt["reason"] = f"corpus missing input cases: {missing_cases}"
    if versioned_mismatches:
        receipt["reason"] = "; ".join(versioned_mismatches[:5])

    for mode, build in (("original_vs_original", None), ("candidate_vs_oracle", candidate)):
        aggregate = receipt[mode]
        for entry in inputs:
            name = entry["name"]
            run = replay(tool, lab, name, build)
            result = run["result"] or {}
            case_ok = (
                run["exit_code"] == 0
                and result.get("total") == 1
                and result.get("passed") == 1
                and not result.get("failures")
            )
            aggregate["cases"].append(
                {
                    "name": name,
                    "ok": case_ok,
                    "command": run["command"],
                    "exit_code": run["exit_code"],
                    "passed": result.get("passed"),
                    "total": result.get("total"),
                    "failures": result.get("failures"),
                    "stderr": run["stderr"],
                }
            )
            aggregate["total"] += 1
            if case_ok:
                aggregate["passed"] += 1
        receipt["checks"][f"{mode}_all_passed"] = (
            aggregate["total"] == len(inputs) and aggregate["passed"] == len(inputs)
        )

    all_ok = all(receipt["checks"].values())
    receipt["outcome"] = "PASS" if all_ok else "FAIL"
    if not all_ok:
        failed = [key for key, value in receipt["checks"].items() if not value]
        receipt["reason"] = "; ".join(filter(None, [receipt["reason"], f"failed checks: {failed}"]))
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(
        json.dumps(
            {
                "schema": receipt["schema"],
                "outcome": receipt["outcome"],
                "reason": receipt["reason"],
                "checks": receipt["checks"],
                "original_passed": receipt["original_vs_original"]["passed"],
                "candidate_passed": receipt["candidate_vs_oracle"]["passed"],
            },
            indent=2,
            ensure_ascii=False,
        )
    )
    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main())
