#!/usr/bin/env python3
"""AC7 roundtrip and message-comparison runner for HDB-5 (PAR-03).

Edits fixtures with both the pinned oracle and the Rust candidate, cross-reads
each result with both programs, verifies preserved unknown metadata, YAML
anchor rejection, CRLF handling, Markdown outside the change, and records the
registered bridge cases and gaps in a reproducible JSON receipt.
"""

from __future__ import annotations

import argparse
import difflib
import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_LOCK = REPO_ROOT / "compat" / "oracle.lock"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-5" / "roundtrip.json"
BRIDGE_CASES = REPO_ROOT / "compat" / "pilot" / "par03-bridge-cases.json"
TIMESTAMP_RE = re.compile(
    r"\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2}(?:[.,]\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?)?\b"
)
UNKNOWN_BLOCK = (
    "# external approval\n"
    "approval:\n"
    "  origin:\n"
    "    app: example-capture\n"
    "  state: awaiting\n"
    "  # Keep this comment and the written values.\n"
    "  version: 1.10\n"
    "  checks: [one, 'two']\n"
    "  note: |\n"
    "    title: text inside a value\n"
    "    ---\n"
    "reviewed: 2026-02-01\n"
    "code: 007\n"
    "ratio: 1.10\n"
    "values: [one, 'two'] # keep flow style\n"
    "external: &external {ratio: 1.10}\n"
    "external_copy: *external\n"
)
EXTRA_NOTES = "## Extra Notes\n\nKeep this section.\n"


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


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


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
    }


def copy_fixture(name: str) -> tuple[Path, Path, Path]:
    temp = Path(tempfile.mkdtemp(prefix="hdb5-roundtrip-"))
    workdir = temp / "work"
    shutil.copytree(REPO_ROOT / "compat" / "fixtures" / name, workdir, symlinks=True)
    return temp, workdir, workdir


def first_task_file(workdir: Path) -> Path:
    tasks = sorted((workdir / "backlog" / "tasks").glob("*.md"))
    if not tasks:
        raise FileNotFoundError(f"no task markdown file under {workdir}")
    return tasks[0]


def task_files_bytes(workdir: Path) -> dict[str, bytes]:
    result = {}
    for path in sorted((workdir / "backlog" / "tasks").glob("*.md")):
        result[path.name] = path.read_bytes()
    return result


def cross_read_views(workdir: Path, oracle: str, candidate: str) -> dict[str, Any]:
    views: dict[str, Any] = {}
    for mode in ("plain", "json"):
        args = ["task", "view", "1", "--" + mode]
        oracle_view = run_program(oracle, workdir, args)
        candidate_view = run_program(candidate, workdir, args)
        views[mode] = {
            "oracle": oracle_view,
            "candidate": candidate_view,
            "equal": oracle_view == candidate_view,
        }
    return views


def compare_views_pair(left: dict[str, Any], right: dict[str, Any]) -> bool:
    return left == right


def full_tree_snapshot(root: Path) -> dict[str, dict[str, Any]]:
    snapshot: dict[str, dict[str, Any]] = {}
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        filenames.sort()
        base = Path(dirpath)
        for name in dirnames:
            path = base / name
            rel = path.relative_to(root).as_posix()
            if path.is_symlink():
                snapshot[rel] = {"kind": "symlink", "target": os.readlink(path)}
            else:
                snapshot[rel] = {
                    "kind": "dir",
                    "mode": stat.S_IMODE(path.stat().st_mode),
                }
        for name in filenames:
            path = base / name
            rel = path.relative_to(root).as_posix()
            if path.is_symlink():
                snapshot[rel] = {"kind": "symlink", "target": os.readlink(path)}
            else:
                snapshot[rel] = {
                    "kind": "file",
                    "sha256": sha256_bytes(path.read_bytes()),
                    "mode": stat.S_IMODE(path.stat().st_mode),
                }
    return snapshot


def tree_change(
    before: dict[str, dict[str, Any]], after: dict[str, dict[str, Any]]
) -> dict[str, list[str]]:
    return {
        "added": sorted(set(after) - set(before)),
        "removed": sorted(set(before) - set(after)),
        "modified": sorted(
            key for key in set(before) & set(after) if before[key] != after[key]
        ),
    }


EMPTY_LOCK_DIR = "backlog/.locks"


def only_allowed_lock_residue(
    changes: dict[str, list[str]], after: dict[str, dict[str, Any]]
) -> bool:
    """True when nothing changed except an optional new empty lock directory.

    Both programs create the shared `backlog/.locks` parent while acquiring a
    lock; a rejected YAML edit must still leave every file, symlink and mode
    untouched and no lock entry behind.
    """
    if changes["removed"] or changes["modified"]:
        return False
    extras = set(changes["added"]) - {EMPTY_LOCK_DIR}
    if extras:
        return False
    if EMPTY_LOCK_DIR in changes["added"]:
        if after[EMPTY_LOCK_DIR]["kind"] != "dir":
            return False
        prefix = EMPTY_LOCK_DIR + "/"
        if any(key.startswith(prefix) for key in after):
            return False
    return True


def lf_facts(data: bytes) -> dict[str, int]:
    lone_lf = 0
    crlf = 0
    for index, byte in enumerate(data):
        if byte == 0x0A:
            if index > 0 and data[index - 1] == 0x0D:
                crlf += 1
            else:
                lone_lf += 1
    return {"crlf_lines": crlf, "lone_lf": lone_lf}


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
    bridge = json.loads(BRIDGE_CASES.read_text(encoding="utf-8"))
    version_run = subprocess.run(
        [candidate, "--version"], cwd=REPO_ROOT, capture_output=True, text=True
    )
    receipt: dict[str, Any] = {
        "schema": "hodei-boards/par03-roundtrip@1",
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
        "bridge_cases": "compat/pilot/par03-bridge-cases.json",
        "cases": {},
        "checks": [],
        "gaps": bridge["gaps"],
        "outcome": "FAIL",
        "reason": None,
    }

    missing = []
    if not Path(oracle).is_file():
        missing.append(f"oracle executable not found: {oracle}")
    if not Path(candidate).is_file():
        missing.append(f"candidate executable not found: {candidate}")
    if missing:
        receipt["outcome"] = "BLOCKED"
        receipt["reason"] = "; ".join(missing)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(json.dumps(receipt, indent=2, ensure_ascii=False))
        return 1

    def record(name: str, passed: bool, detail: Any = None) -> None:
        receipt["checks"].append({"id": name, "outcome": "PASS" if passed else "FAIL", "detail": detail})

    # 1. Unknown metadata / anchor-alias preservation and cross-read.
    unknown: dict[str, Any] = {}
    edited_texts: dict[str, str] = {}
    edited_raw: dict[str, bytes] = {}
    for label, binary in (("oracle", oracle), ("candidate", candidate)):
        temp, workdir, _ = copy_fixture("par03-unknown-metadata")
        result = run_program(binary, workdir, ["task", "edit", "1", "--status", "In Progress"])
        task_path = first_task_file(workdir)
        raw = task_path.read_bytes()
        text = raw.decode("utf-8")
        edited_texts[label] = normalize(text, workdir)
        edited_raw[label] = raw
        views = cross_read_views(workdir, oracle, candidate)
        unknown[label] = {
            "edit": result,
            "unknown_block_preserved": UNKNOWN_BLOCK in text,
            "extra_notes_preserved": EXTRA_NOTES in text,
            "views": views,
            "views_equal": all(entry["equal"] for entry in views.values()),
            "file_sha256": sha256_bytes(raw),
        }
        record(f"unknown_metadata.{label}.edit_ok", result["exit_code"] == 0 and not result["stderr"], result)
        record(f"unknown_metadata.{label}.unknown_block_preserved", UNKNOWN_BLOCK in text)
        record(f"unknown_metadata.{label}.extra_notes_preserved", EXTRA_NOTES in text)
        record(f"unknown_metadata.{label}.cross_read_equal", all(entry["equal"] for entry in views.values()))
        shutil.rmtree(temp, ignore_errors=True)
    files_equal = edited_texts["oracle"] == edited_texts["candidate"]
    receipt["cases"]["unknown_metadata"] = {
        "programs": unknown,
        "files_equal_after_timestamp_normalization": files_equal,
    }
    record("unknown_metadata.files_equal_after_timestamp_normalization", files_equal)
    if not files_equal:
        receipt["cases"]["unknown_metadata"]["diff"] = "".join(
            difflib.unified_diff(
                edited_texts["oracle"].splitlines(True),
                edited_texts["candidate"].splitlines(True),
                fromfile="oracle",
                tofile="candidate",
            )
        )[:2000]

    # 2. Markdown section outside the change (description edit keeps Extra Notes).
    markdown: dict[str, Any] = {}
    markdown_texts: dict[str, str] = {}
    for label, binary in (("oracle", oracle), ("candidate", candidate)):
        temp, workdir, _ = copy_fixture("par03-unknown-metadata")
        result = run_program(binary, workdir, ["task", "edit", "1", "--description", "Replacement body."])
        task_path = first_task_file(workdir)
        text = task_path.read_bytes().decode("utf-8")
        markdown_texts[label] = normalize(text, workdir)
        views = cross_read_views(workdir, oracle, candidate)
        markdown[label] = {
            "edit": result,
            "extra_notes_preserved": EXTRA_NOTES in text,
            "description_updated": "Replacement body." in text,
            "views": views,
            "views_equal": all(entry["equal"] for entry in views.values()),
        }
        record(f"markdown_outside_change.{label}.edit_ok", result["exit_code"] == 0 and not result["stderr"], result)
        record(f"markdown_outside_change.{label}.extra_notes_preserved", EXTRA_NOTES in text)
        record(f"markdown_outside_change.{label}.description_updated", "Replacement body." in text)
        record(f"markdown_outside_change.{label}.cross_read_equal", all(entry["equal"] for entry in views.values()))
        shutil.rmtree(temp, ignore_errors=True)
    markdown_equal = markdown_texts["oracle"] == markdown_texts["candidate"]
    receipt["cases"]["markdown_outside_change"] = {
        "programs": markdown,
        "files_equal_after_timestamp_normalization": markdown_equal,
    }
    record("markdown_outside_change.files_equal_after_timestamp_normalization", markdown_equal)

    # 3. CRLF roundtrip with cross-read and documented raw divergence.
    crlf: dict[str, Any] = {}
    crlf_normalized: dict[str, str] = {}
    for label, binary in (("oracle", oracle), ("candidate", candidate)):
        temp, workdir, _ = copy_fixture("par03-crlf")
        source_path = first_task_file(workdir)
        fixture_bytes = source_path.read_bytes()
        fixture_facts = lf_facts(fixture_bytes)
        result = run_program(binary, workdir, ["task", "edit", "1", "--status", "In Progress"])
        raw = source_path.read_bytes()
        facts = lf_facts(raw)
        text = raw.decode("utf-8")
        views = cross_read_views(workdir, oracle, candidate)
        crlf_normalized[label] = normalize(raw.decode("utf-8").replace("\r\n", "\n"), workdir)
        crlf[label] = {
            "edit": result,
            "raw_sha256": sha256_bytes(raw),
            "fixture_lf_facts": fixture_facts,
            "edited_lf_facts": facts,
            "candidate_preserves_crlf": facts["lone_lf"] == 0,
            "unknown_crlf_preserved": "approval:\r\n  state: awaiting\r\n" in text,
            "body_crlf_preserved": "## Description\r\n\r\nOriginal body.\r\n" in text,
            "views": views,
            "views_equal": all(entry["equal"] for entry in views.values()),
        }
        record(f"crlf_roundtrip.{label}.edit_ok", result["exit_code"] == 0 and not result["stderr"], result)
        record(f"crlf_roundtrip.{label}.cross_read_equal", all(entry["equal"] for entry in views.values()))
        if label == "candidate":
            record("crlf_roundtrip.candidate.no_lone_lf", facts["lone_lf"] == 0, facts)
            record("crlf_roundtrip.candidate.unknown_crlf_preserved", "approval:\r\n  state: awaiting\r\n" in text)
            record("crlf_roundtrip.candidate.body_crlf_preserved", "## Description\r\n\r\nOriginal body.\r\n" in text)
        shutil.rmtree(temp, ignore_errors=True)
    crlf_equal = crlf_normalized["oracle"] == crlf_normalized["candidate"]
    receipt["cases"]["crlf_roundtrip"] = {
        "programs": crlf,
        "raw_files_equal": crlf["oracle"]["raw_sha256"] == crlf["candidate"]["raw_sha256"],
        "files_equal_after_eol_and_timestamp_normalization": crlf_equal,
        "known_divergence": "El candidato conserva CRLF exacto; el original mezcla EOL por campos propios y elimina una linea en blanco. Ambos programas leen el resultado del otro con salida identica.",
    }
    record("crlf_roundtrip.files_equal_after_eol_and_timestamp_normalization", crlf_equal)
    record("crlf_roundtrip.oracle_raw_differs_expected", not receipt["cases"]["crlf_roundtrip"]["raw_files_equal"])

    # 4. Anchor/merge rejection message comparison and untouched tree.
    anchor: dict[str, Any] = {}
    commands = [
        ("anchor", ["task", "edit", "1", "--status", "In Progress"]),
        ("merge", ["task", "edit", "2", "--clear-due-date"]),
    ]
    for label, binary in (("oracle", oracle), ("candidate", candidate)):
        temp, workdir, _ = copy_fixture("par03-anchor-merge")
        before = task_files_bytes(workdir)
        before_tree = full_tree_snapshot(workdir)
        results = {}
        for name, command in commands:
            result = run_program(binary, workdir, command)
            after = task_files_bytes(workdir)
            after_tree = full_tree_snapshot(workdir)
            changes = tree_change(before_tree, after_tree)
            if label == "candidate":
                intact = not changes["added"] and not changes["removed"] and not changes["modified"]
                results[name] = {
                    "command": command,
                    "result": result,
                    "tree_unchanged": before == after,
                    "full_tree_changes": changes,
                    "full_tree_unchanged": intact,
                }
                record(f"anchor_merge_rejection.{label}.{name}.rejected", result["exit_code"] == 1, result)
                record(f"anchor_merge_rejection.{label}.{name}.tree_unchanged", before == after)
                record(
                    f"anchor_merge_rejection.{label}.{name}.full_tree_unchanged",
                    intact,
                    {"changes": changes},
                )
            else:
                intact = only_allowed_lock_residue(changes, after_tree)
                results[name] = {
                    "command": command,
                    "result": result,
                    "tree_unchanged": before == after,
                    "full_tree_changes": changes,
                    "full_tree_unchanged_except_known_lock_dir": intact,
                }
                record(f"anchor_merge_rejection.{label}.{name}.rejected", result["exit_code"] == 1, result)
                record(f"anchor_merge_rejection.{label}.{name}.tree_unchanged", before == after)
                record(
                    f"anchor_merge_rejection.{label}.{name}.full_tree_unchanged_except_known_lock_dir",
                    intact,
                    {"changes": changes, "known_residue": "backlog/.locks (empty dir emitted by oracle lock helper)"},
                )
        anchor[label] = results
        shutil.rmtree(temp, ignore_errors=True)
    messages_equal = {}
    for name, command in commands:
        oracle_result = anchor["oracle"][name]["result"]
        candidate_result = anchor["candidate"][name]["result"]
        equal = oracle_result["stderr"] == candidate_result["stderr"] and oracle_result["exit_code"] == candidate_result["exit_code"]
        messages_equal[name] = equal
        record(f"anchor_merge_rejection.{name}.messages_equal", equal, {"oracle": oracle_result["stderr"], "candidate": candidate_result["stderr"]})
    receipt["cases"]["anchor_merge_rejection"] = {
        "programs": anchor,
        "messages_equal": messages_equal,
        "full_tree_policy": "El candidato debe dejar el arbol identico (ficheros, directorios, modos y symlinks; cero cambios). El oraculo registra aparte su residuo conocido backlog/.locks vacio para comparar el mismo alcance sin presentarlo como PASS del candidato.",
        "full_tree_allowance": "Solo el registro del oraculo admite la aparicion de backlog/.locks vacio (residuo de su lock helper); el candidato se valida estricto y rechaza antes de crear el lock.",
    }

    # 5. Message comparisons for ambiguity and not-found.
    messages: dict[str, Any] = {}
    message_cases = [
        ("ambiguous", "par03-ambiguous", ["task", "edit", "1", "--status", "Done"], "Task ID TASK-1 is ambiguous; 2 files match:"),
        ("not_found", "par03-unknown-metadata", ["task", "edit", "99", "--status", "Done"], "Task 99 not found."),
    ]
    for name, fixture, command, expected_prefix in message_cases:
        entry: dict[str, Any] = {}
        for label, binary in (("oracle", oracle), ("candidate", candidate)):
            temp, workdir, _ = copy_fixture(fixture)
            result = run_program(binary, workdir, command)
            entry[label] = result
            record(
                f"messages.{name}.{label}.rejected_with_prefix",
                result["exit_code"] == 1 and expected_prefix in result["stderr"],
                result["stderr"],
            )
            shutil.rmtree(temp, ignore_errors=True)
        equal = entry["oracle"] == entry["candidate"]
        entry["equal"] = equal
        messages[name] = entry
        record(f"messages.{name}.equal", equal, {"oracle": entry["oracle"], "candidate": entry["candidate"]})
    receipt["cases"]["messages"] = messages

    # 6. Bridge registration consistency with observed messages.
    case_index = {case["id"]: case for case in bridge["cases"]}
    expected_anchor = case_index["reject-anchor-owned-key"]["message_comparison"]["oracle"]
    expected_merge = case_index["reject-merge-owned-key"]["message_comparison"]["oracle"]
    record(
        "bridge_cases.anchor_message_registered",
        expected_anchor in anchor["oracle"]["anchor"]["result"]["stderr"],
        anchor["oracle"]["anchor"]["result"]["stderr"],
    )
    record(
        "bridge_cases.merge_message_registered",
        expected_merge in anchor["oracle"]["merge"]["result"]["stderr"],
        anchor["oracle"]["merge"]["result"]["stderr"],
    )

    passed = all(check["outcome"] == "PASS" for check in receipt["checks"])
    receipt["outcome"] = "PASS" if passed else "FAIL"
    if not passed:
        failed = [check["id"] for check in receipt["checks"] if check["outcome"] != "PASS"]
        receipt["reason"] = "failed checks: " + ", ".join(failed)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps({k: receipt[k] for k in ("schema", "outcome", "reason", "oracle", "candidate")}, indent=2, ensure_ascii=False))
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
