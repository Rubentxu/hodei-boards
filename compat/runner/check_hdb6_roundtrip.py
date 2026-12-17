#!/usr/bin/env python3
"""AC6 roundtrip runner for HDB-6 (PAR-04).

Edits a copy of the par04-editorial fixture in both directions
(candidate -> oracle -> candidate and oracle -> candidate -> oracle),
checks that acceptance criteria and Definition of Done keep sequential
indices and checked state, that plan, notes, comments and final summary keep
their replace/append contract including comment author and created date, that
preserved frontmatter stays intact, that fenced marker examples survive, that
the second program edits the first program's output without marker migration,
and that both programs render identical plain and JSON views of the final
file.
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

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_LOCK = REPO_ROOT / "compat" / "oracle.lock"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-6" / "roundtrip.json"
FIXTURE = REPO_ROOT / "compat" / "fixtures" / "par04-editorial"
TASK_FILE = "backlog/tasks/task-1 - Fenced.md"
FENCE_BLOCK = "```markdown\n<!-- AC:BEGIN -->\n- [ ] #1 example in fence\n<!-- AC:END -->\n<!-- SECTION:NOTES:BEGIN -->\nfenced notes example\n<!-- SECTION:NOTES:END -->\n```"
INLINE_EXAMPLE = "Inline mention of <!-- SECTION:NOTES:END --> stays literal."
MARKER_TOKENS = [
    "<!-- SECTION:DESCRIPTION:BEGIN -->",
    "<!-- SECTION:DESCRIPTION:END -->",
    "<!-- SECTION:PLAN:BEGIN -->",
    "<!-- SECTION:PLAN:END -->",
    "<!-- SECTION:NOTES:BEGIN -->",
    "<!-- SECTION:NOTES:END -->",
    "<!-- SECTION:FINAL_SUMMARY:BEGIN -->",
    "<!-- SECTION:FINAL_SUMMARY:END -->",
    "<!-- AC:BEGIN -->",
    "<!-- AC:END -->",
    "<!-- DOD:BEGIN -->",
    "<!-- DOD:END -->",
    "<!-- COMMENTS:BEGIN -->",
    "<!-- COMMENTS:END -->",
]
TIMESTAMP_RE = re.compile(
    r"\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2}(?:[.,]\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?)?\b"
)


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


def load_toml(path: Path) -> dict[str, Any]:
    import tomllib

    return tomllib.loads(path.read_text(encoding="utf-8"))


def workspace_root() -> Path:
    for candidate in [REPO_ROOT, *REPO_ROOT.parents]:
        if (candidate / "lab" / "backlog-md-oracle").exists():
            return candidate
    return REPO_ROOT.parent


def normalize(text: str, workdir: Path) -> str:
    text = text.replace(str(workdir), "<WORKDIR>")
    text = text.replace(str(workdir.resolve()), "<WORKDIR>")
    return TIMESTAMP_RE.sub("<TIMESTAMP>", text)


def run_program(binary: str, workdir: Path, args: list[str]) -> dict[str, Any]:
    env = dict(os.environ)
    env.update({"NO_COLOR": "1", "TZ": "UTC", "LC_ALL": "C.UTF-8"})
    env.pop("BACKLOG_CWD", None)
    completed = subprocess.run(
        [binary, *args],
        cwd=workdir,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=30,
    )
    return {
        "exit_code": completed.returncode,
        "stdout": normalize(completed.stdout, workdir),
        "stderr": normalize(completed.stderr, workdir),
        "stdout_raw": completed.stdout,
        "stderr_raw": completed.stderr,
    }


def strip_raw(result: dict[str, Any]) -> dict[str, Any]:
    return {key: result[key] for key in ("exit_code", "stdout", "stderr")}


def view_json(binary: str, workdir: Path) -> dict[str, Any]:
    result = run_program(binary, workdir, ["task", "view", "1", "--json"])
    if result["exit_code"] != 0:
        raise RuntimeError(f"view --json failed: {result['stderr']}")
    return json.loads(result["stdout_raw"])["task"]


def view_plain(binary: str, workdir: Path) -> dict[str, Any]:
    return strip_raw(run_program(binary, workdir, ["task", "view", "1", "--plain"]))


def marker_counts(content: str) -> dict[str, int]:
    return {token: content.count(token) for token in MARKER_TOKENS}


def criteria_tuple(items: list[dict[str, Any]]) -> list[tuple[int, str, bool]]:
    return [(int(item["index"]), str(item["text"]), bool(item["checked"])) for item in items]


def comments_tuple(items: list[dict[str, Any]]) -> list[tuple[int, str, Any, bool]]:
    result = []
    for item in items:
        created = item.get("createdAt")
        result.append(
            (
                int(item["index"]),
                str(item["body"]),
                item.get("author") if item.get("author") is not None else None,
                bool(created),
            )
        )
    return result


def edit_args(
    style: str,
    label: str,
    author: str,
    phase: str,
) -> list[str]:
    if phase == "first":
        return [
            "task",
            "edit",
            "1",
            "--ac",
            f"{label} criterion",
            "--check-ac",
            "3",
            "--dod",
            f"{label} done",
            "--check-dod",
            "3",
            "--uncheck-dod",
            "2",
            "--plan",
            f"{label} plan",
            "--append-plan",
            f"{label} plan step",
            "--notes",
            f"{label} notes",
            "--append-notes",
            f"{label} notes tail",
            "--comment",
            f"{label} comment",
            "--comment-author",
            author,
            "--final-summary",
            f"{label} summary",
            "--append-final-summary",
            f"{label} summary tail",
        ]
    if phase == "second":
        return [
            "task",
            "edit",
            "1",
            "--check-ac",
            "1",
            "--remove-ac",
            "2",
            "--append-notes",
            f"{label} notes append",
            "--comment",
            f"{label} comment",
            "--comment-author",
            author,
            "--uncheck-dod",
            "1",
            "--append-plan",
            f"{label} plan append",
        ]
    return [
        "task",
        "edit",
        "1",
        "--append-notes",
        f"{label} notes append",
        "--comment",
        f"{label} comment",
        "--comment-author",
        author,
        "--append-final-summary",
        f"{label} summary append",
    ]


def check_case(
    case_name: str,
    first_program: str,
    second_program: str,
    third_program: str,
    binaries: dict[str, str],
    oracle_bin: str,
    candidate_bin: str,
) -> dict[str, Any]:
    temp = Path(tempfile.mkdtemp(prefix="hdb6-roundtrip-"))
    workdir = temp / "work"
    shutil.copytree(FIXTURE, workdir, symlinks=True)
    try:
        labels = {
            "first": {
                "program": first_program,
                "label": "Rust" if first_program == "candidate" else "Oracle",
                "author": "rust-agent" if first_program == "candidate" else "oracle",
            },
            "second": {
                "program": second_program,
                "label": "Rust" if second_program == "candidate" else "Oracle",
                "author": "rust-agent" if second_program == "candidate" else "oracle",
            },
            "third": {
                "program": third_program,
                "label": "Rust" if third_program == "candidate" else "Oracle",
                "author": "rust-agent" if third_program == "candidate" else "oracle",
            },
        }
        steps: list[dict[str, Any]] = []
        marker_changes: dict[str, Any] = {}
        for phase in ("first", "second", "third"):
            spec = labels[phase]
            binary = binaries[spec["program"]]
            args = edit_args(spec["program"], spec["label"], spec["author"], phase)
            before = (workdir / TASK_FILE).read_text(encoding="utf-8")
            result = run_program(binary, workdir, args)
            after = (workdir / TASK_FILE).read_text(encoding="utf-8")
            steps.append(
                {
                    "phase": phase,
                    "program": spec["program"],
                    "command": [binary, *args],
                    "result": strip_raw(result),
                    "marker_counts_unchanged": marker_counts(before) == marker_counts(after),
                }
            )
            marker_changes[f"{phase}_markers_unchanged"] = marker_counts(before) == marker_counts(after)

        first = labels["first"]
        second = labels["second"]
        third = labels["third"]
        oracle_task = view_json(oracle_bin, workdir)
        candidate_task = view_json(candidate_bin, workdir)
        oracle_plain = view_plain(oracle_bin, workdir)
        candidate_plain = view_plain(candidate_bin, workdir)
        raw = (workdir / TASK_FILE).read_text(encoding="utf-8")

        expected_ac = [
            (1, "real one", True),
            (2, f"{first['label']} criterion", True),
        ]
        expected_dod = [
            (1, "done item", False),
            (2, "pending item", False),
            (3, f"{first['label']} done", True),
        ]
        expected_plan = f"{first['label']} plan\n\n{first['label']} plan step\n\n{second['label']} plan append"
        expected_notes = f"{first['label']} notes\n\n{first['label']} notes tail\n\n{second['label']} notes append\n\n{third['label']} notes append"
        expected_summary = f"{first['label']} summary\n\n{first['label']} summary tail\n\n{third['label']} summary append"
        expected_comments = [
            (1, f"{first['label']} comment", first["author"], True),
            (2, f"{second['label']} comment", second["author"], True),
            (3, f"{third['label']} comment", third["author"], True),
        ]
        checks = {
            "all_edits_exited_zero": all(step["result"]["exit_code"] == 0 for step in steps),
            "ac_indices_and_checks": criteria_tuple(oracle_task["acceptanceCriteria"]) == expected_ac,
            "dod_indices_and_checks": criteria_tuple(oracle_task["definitionOfDone"]) == expected_dod,
            "plan_content": oracle_task.get("implementationPlan") == expected_plan,
            "notes_content": oracle_task.get("implementationNotes") == expected_notes,
            "final_summary_content": oracle_task.get("finalSummary") == expected_summary,
            "comments_author_and_created": comments_tuple(oracle_task["comments"]) == expected_comments,
            "custom_field_preserved": "custom_field: keep-me" in raw,
            "fence_example_preserved": FENCE_BLOCK in raw,
            "inline_example_preserved": INLINE_EXAMPLE in raw,
            "second_program_no_marker_migration": marker_changes["second_markers_unchanged"],
            "json_views_equal": oracle_task == candidate_task,
            "plain_views_equal": oracle_plain == candidate_plain,
        }
        return {
            "steps": steps,
            "checks": checks,
            "all_passed": all(checks.values()),
            "marker_changes": marker_changes,
            "final_task": {
                "acceptanceCriteria": oracle_task["acceptanceCriteria"],
                "definitionOfDone": oracle_task["definitionOfDone"],
                "implementationPlan": oracle_task.get("implementationPlan"),
                "implementationNotes": oracle_task.get("implementationNotes"),
                "finalSummary": oracle_task.get("finalSummary"),
                "comments": oracle_task["comments"],
            },
        }
    finally:
        shutil.rmtree(temp, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lock", default=str(DEFAULT_LOCK))
    parser.add_argument("--oracle-bin", default=None)
    parser.add_argument("--candidate-bin", default=os.environ.get("HODEI_CANDIDATE_BIN"))
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    args = parser.parse_args()
    if not args.candidate_bin:
        print("--candidate-bin or HODEI_CANDIDATE_BIN is required", file=sys.stderr)
        return 2

    lock = load_toml(Path(args.lock))
    oracle = args.oracle_bin or str(workspace_root() / lock["executable"]["path"])
    candidate = args.candidate_bin
    output = Path(args.output)
    version_run = subprocess.run(
        [candidate, "--version"], cwd=REPO_ROOT, capture_output=True, text=True
    )
    receipt: dict[str, Any] = {
        "schema": "hodei-boards/par04-roundtrip@1",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": git_state(),
        "oracle": {
            "commit": lock["snapshot"]["commit"],
            "source_digest": lock["snapshot"]["source_digest"],
            "path": oracle,
            "sha256": sha256_file(Path(oracle)) if Path(oracle).is_file() else None,
        },
        "candidate": {
            "path": candidate,
            "sha256": sha256_file(Path(candidate)) if Path(candidate).is_file() else None,
            "version": version_run.stdout.strip(),
        },
        "fixture": "compat/fixtures/par04-editorial",
        "cases": {},
        "outcome": "FAIL",
        "reason": None,
    }

    missing = []
    if not Path(oracle).is_file():
        missing.append(f"oracle executable not found: {oracle}")
    if not Path(candidate).is_file():
        missing.append(f"candidate executable not found: {candidate}")
    if not (FIXTURE / TASK_FILE).is_file():
        missing.append(f"fixture task not found: {FIXTURE / TASK_FILE}")
    if missing:
        receipt["outcome"] = "BLOCKED"
        receipt["reason"] = "; ".join(missing)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(json.dumps(receipt, indent=2, ensure_ascii=False))
        return 1

    binaries = {"oracle": oracle, "candidate": candidate}
    receipt["cases"]["candidate-oracle-candidate"] = check_case(
        "candidate-oracle-candidate", "candidate", "oracle", "candidate", binaries, oracle, candidate
    )
    receipt["cases"]["oracle-candidate-oracle"] = check_case(
        "oracle-candidate-oracle", "oracle", "candidate", "oracle", binaries, oracle, candidate
    )
    all_ok = all(case["all_passed"] for case in receipt["cases"].values())
    receipt["outcome"] = "PASS" if all_ok else "FAIL"
    if not all_ok:
        failed = [
            f"{name}: " + ",".join(key for key, value in case["checks"].items() if not value)
            for name, case in receipt["cases"].items()
            if not case["all_passed"]
        ]
        receipt["reason"] = "; ".join(failed)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps({"schema": receipt["schema"], "outcome": receipt["outcome"], "reason": receipt["reason"]}, indent=2, ensure_ascii=False))
    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main())
