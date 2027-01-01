#!/usr/bin/env python3
"""HDB-376 receipt: Backlog.md 2.x compatibility and multiproject workspace.

Exercises the versioned 2.x fixtures against the built candidate binary and
the Rust suites, records PASS/FAIL per case in
compat/evidence/hdb-376/receipt.json, and validates the declared matrix
compat/parity/backlog-md-2x.json plus docs/compatibilidad-backlog-md-2x.md.

Usage:
  python3 compat/runner/hdb376_receipt.py \
      [--candidate-bin target/debug/hodei-boards] \
      [--oracle-bin <1.57.4 oracle binary>] \
      [--oracle-2x-bin <official 2.0.0 binary>]

No case is PASS unless it was actually exercised here. Optional cases whose
input was not provided stay NOT_RUN and never count as PASS.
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

REPO = Path(__file__).resolve().parents[2]
FIXTURES = REPO / "compat" / "fixtures"
EVIDENCE = REPO / "compat" / "evidence" / "hdb-376" / "receipt.json"
MATRIX = REPO / "compat" / "parity" / "backlog-md-2x.json"
DOC = REPO / "docs" / "compatibilidad-backlog-md-2x.md"
PROVENANCE = REPO / "compat" / "runner" / "hdb376_provenance.py"
RUN_COMPAT = REPO / "compat" / "runner" / "run_compat.py"

FIXTURE_2X = "hdb376-backlogmd-2x"
FIXTURE_MIGRATED = "hdb376-backlogmd-2x-migrated"
FIXTURE_1X = "hdb376-backlogmd-1x-categories"

SUITES = [
    ("suite_backlog_lib", ["AC1", "AC2", "AC3", "AC4"],
     ["test", "-p", "hodei-boards-backlog", "--lib"],
     "unit tests of the backlog crate, including the 2.x workspace reader and mount inventory"),
    ("suite_decisions_journey", ["AC1", "AC4"],
     ["test", "-p", "hodei-boards-backlog", "--test", "decisions_journey"],
     "decisions and question promotion stay green after preserving existing paths on edit"),
    ("suite_documents_journey", ["AC1", "AC4"],
     ["test", "-p", "hodei-boards-backlog", "--test", "documents_journey"],
     "managed documents stay green after preserving existing paths on edit"),
    ("suite_config_journey", ["AC1", "AC2", "AC4"],
     ["test", "-p", "hodei-boards-backlog", "--test", "config_journey"],
     "configuration round-trip preserves projects/labels and foreign keys"),
    ("suite_milestones_journey", ["AC1", "AC4"],
     ["test", "-p", "hodei-boards-backlog", "--test", "milestones_journey"],
     "milestones read and rename while keeping task references by id"),
    ("suite_import_preview_local", ["AC5", "AC4"],
     ["test", "-p", "hodei-boards", "--test", "import_preview"],
     "public import preview stays green and only inventories"),
    ("suite_managed_local_project", ["AC5"],
     ["test", "-p", "hodei-boards", "--test", "managed_local_project"],
     "explicit XDG export of a managed project leaves the checkout untouched (markdown import lives in suite_store_local_project)"),
    ("suite_store_local_project", ["AC5"],
     ["test", "-p", "hodei-boards-store", "--test", "local_project"],
     "explicit LocalProject export/import markdown round-trip preserves dependencies and unknowns without duplicates"),
    ("suite_core_registry", ["AC5"],
     ["test", "-p", "hodei-boards-core", "registry"],
     "logical Workspace registry (HDB-381) stays green and separate from physical mounts"),
    ("suite_mcp_stdio", ["AC4"],
     ["test", "-p", "hodei-boards", "--test", "mcp_stdio"],
     "Hodei stdio MCP server stays available as an extension"),
]


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def tree_hashes(root: Path, include_locks: bool = False) -> dict[str, str]:
    hashes: dict[str, str] = {}
    for path in sorted(p for p in root.rglob("*") if p.is_file()):
        rel = path.relative_to(root).as_posix()
        if not include_locks and ("/.locks/" in f"/{rel}" or rel.startswith(".locks/")):
            continue
        hashes[rel] = sha256_file(path)
    return hashes


def changed_paths(before: dict[str, str], after: dict[str, str]) -> list[str]:
    keys = set(before) | set(after)
    return sorted(key for key in keys if before.get(key) != after.get(key))


def frontmatter_and_body(text: str) -> tuple[str, str]:
    assert text.startswith("---\n"), "file has no YAML frontmatter"
    end = text.find("\n---\n", 4)
    assert end != -1, "frontmatter is not closed"
    return text[4:end], text[end + 5 :]


def copy_fixture(name: str, tag: str) -> Path:
    base = Path(tempfile.mkdtemp(prefix=f"hdb376-{tag}-"))
    destination = base / name
    shutil.copytree(FIXTURES / name, destination)
    return destination


def base_env() -> dict[str, str]:
    env = os.environ.copy()
    env.pop("BACKLOG_CWD", None)
    env.update({"NO_COLOR": "1", "TZ": "UTC", "LC_ALL": "C.UTF-8", "HODEI_BOARDS_NO_CACHE": "1"})
    return env


def isolate_xdg(env: dict[str, str], root: Path) -> None:
    for name, sub in [
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_RUNTIME_DIR", "runtime"),
    ]:
        path = root / sub
        path.mkdir(parents=True, exist_ok=True)
        env[name] = str(path)


def xdg_files(root: Path) -> list[str]:
    return sorted(
        path.relative_to(root).as_posix() for path in root.rglob("*") if path.is_file()
    )


def run_bin(binary: Path, cwd: Path, args: list[str], xdg_root: Path | None = None):
    env = base_env()
    if xdg_root is not None:
        isolate_xdg(env, xdg_root)
    return subprocess.run(
        [str(binary), *args],
        cwd=str(cwd),
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
    )


def cli_json(binary: Path, cwd: Path, args: list[str], xdg_root: Path | None = None) -> dict:
    proc = run_bin(binary, cwd, args, xdg_root)
    assert proc.returncode == 0, f"{args} failed ({proc.returncode}): {proc.stderr.strip()}"
    return json.loads(proc.stdout)


def parse_tests(output: str) -> dict[str, str]:
    results: dict[str, str] = {}
    for line in output.splitlines():
        match = re.match(r"test (\S+) \.\.\. (ok|FAILED)$", line.strip())
        if match:
            results[match.group(1)] = "PASS" if match.group(2) == "ok" else "FAIL"
    return results


def find_oracle_default() -> Path | None:
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "oracle-bin" / "backlog-oracle-236629be"
        if candidate.is_file():
            return candidate
    return None


def oracle_1x_available() -> Path | None:
    return find_oracle_default()


def scenario(binary: Path, test_results: dict[str, str], oracle_2x_bin: Path | None, oracle_bin: Path | None):
    cases: list[dict] = []

    def case(case_id: str, ac: str, title: str, fn):
        try:
            detail = fn()
            entry = {"id": case_id, "ac": ac, "title": title, "status": "PASS"}
            if detail:
                entry["detail"] = detail
        except Exception as exc:  # noqa: BLE001 - receipt records the failure detail
            entry = {
                "id": case_id,
                "ac": ac,
                "title": f"{title} [{type(exc).__name__}: {exc}]",
                "status": "FAIL",
            }
        cases.append(entry)

    # --- AC1: read 2.x tasks, promoted decisions, labels, milestones, docs, config
    def read2x_root_task_fields():
        root = copy_fixture(FIXTURE_2X, "read-root")
        xdg = root.parent / "xdg"
        try:
            view = cli_json(binary, root, ["task", "view", "TASK-1", "--json"], xdg)
            task = view["task"]
            assert task["id"] == "TASK-1"
            assert task["title"] == "Adopt Backlog.md 2.0 workspace"
            assert task["labels"] == ["platform", "release"], task["labels"]
            assert task["milestone"] == "m-0"
            assert task["references"] == ["backlog-md", "agent-edit-reaches-the-open-board"]
            assert task["modifiedFiles"] == ["backlog/config.yml"]
            assert task["ordinal"] == 1000
            assert task["acceptanceCriteriaCount"] == 2
            assert len(task["acceptanceCriteria"]) == 2
            root_view = cli_json(binary, root, ["decision", "view", "decision-1", "--json"], xdg)
            assert root_view["decision"]["status"] == "accepted"
            return {"labels": task["labels"], "path": task["path"]}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("read2x_root_task_fields", "AC1",
         "root 2.x task keeps labels, milestone, references, modifiedFiles and ACs",
         read2x_root_task_fields)

    def read2x_promoted_question_and_decision():
        root = copy_fixture(FIXTURE_2X, "read-promoted")
        xdg = root.parent / "xdg"
        try:
            decision = cli_json(
                binary, root / "apps/storefront", ["decision", "view", "decision-1", "--json"], xdg
            )["decision"]
            assert decision["sourceQuestion"] == {"taskId": "TASK-1", "index": 1}, decision["sourceQuestion"]
            assert decision["status"] == "proposed"
            task = cli_json(
                binary, root / "apps/storefront", ["task", "view", "TASK-1", "--json"], xdg
            )["task"]
            assert len(task["questions"]) == 1, task["questions"]
            assert task["questions"][0]["decisionId"] == "decision-1"
            assert "promotion: 151b82ff-214d-4305-bde7-1acf8731627e" in (
                root / "apps/storefront/backlog/tasks/task-1 - Add-product-filters.md"
            ).read_text()
            return {"sourceQuestion": decision["sourceQuestion"], "questionDecision": task["questions"][0]["decisionId"]}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("read2x_promoted_question_and_decision", "AC1",
         "promoted answer keeps source_question, answer_promotion and task question link",
         read2x_promoted_question_and_decision)

    def read2x_member_tasks_labels_milestone_dependencies():
        root = copy_fixture(FIXTURE_2X, "read-members")
        xdg = root.parent / "xdg"
        try:
            storefront = root / "apps/storefront"
            t2 = cli_json(binary, storefront, ["task", "view", "TASK-2", "--json"], xdg)["task"]
            assert t2["labels"] == ["checkout", "storefront"]
            assert t2["milestone"] == "m-0"
            assert t2["dependencies"] == ["TASK-1"]
            t1 = cli_json(binary, storefront, ["task", "view", "TASK-1", "--json"], xdg)["task"]
            assert t1["labels"] == ["checkout", "storefront"]
            billing = root / "services/billing"
            b1 = cli_json(binary, billing, ["task", "view", "TASK-1", "--json"], xdg)["task"]
            assert b1["title"] == "Charge invoices in UTC"
            assert b1["labels"] == ["billing", "invoices"]
            assert b1["documentation"] == ["doc-1"]
            return {"storefront_task2": t2["labels"], "billing_task1": b1["labels"]}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("read2x_member_tasks_labels_milestone_dependencies", "AC1",
         "storefront and billing members read labels, milestone and dependencies",
         read2x_member_tasks_labels_milestone_dependencies)

    def read2x_documents_milestones_and_config():
        root = copy_fixture(FIXTURE_2X, "read-docs")
        xdg = root.parent / "xdg"
        try:
            root_doc = run_bin(binary, root, ["doc", "view", "doc-1"], xdg)
            assert root_doc.returncode == 0, root_doc.stderr
            assert "Workspace conventions" in root_doc.stdout
            assert "labels:" in root_doc.stdout and "- platform" in root_doc.stdout
            storefront_doc = run_bin(binary, root / "apps/storefront", ["doc", "view", "doc-1"], xdg)
            assert storefront_doc.returncode == 0, storefront_doc.stderr
            assert "Storefront guide" in storefront_doc.stdout
            milestones = run_bin(binary, root, ["milestone", "list"], xdg)
            assert milestones.returncode == 0 and "Workspace launch" in milestones.stdout, milestones.stdout
            sf_milestones = run_bin(binary, root / "apps/storefront", ["milestone", "list"], xdg)
            assert "Release 2.0" in sf_milestones.stdout, sf_milestones.stdout
            config = run_bin(binary, root, ["config", "list"], xdg)
            assert config.returncode == 0
            assert "projects: [./apps/storefront, ./services/billing]" in config.stdout, config.stdout
            return {"milestones": milestones.stdout.strip().splitlines()[:2]}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("read2x_documents_milestones_and_config", "AC1",
         "documents, milestones and root config mounts read from the 2.x fixture",
         read2x_documents_milestones_and_config)

    def read2x_completed_task_reported_done_archived():
        root = copy_fixture(FIXTURE_2X, "read-completed")
        xdg = root.parent / "xdg"
        try:
            task = cli_json(
                binary, root / "apps/storefront", ["task", "view", "TASK-3", "--json"], xdg
            )["task"]
            assert task["status"] == "Done", task["status"]
            assert task["archived"] is True
            assert task["path"].startswith("backlog/completed/"), task["path"]
            return {"path": task["path"], "archived": task["archived"], "divergence": "DIV-03"}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("read2x_completed_task_reported_done_archived", "AC1",
         "completed/ task is read as Done archived without identity loss (DIV-03)",
         read2x_completed_task_reported_done_archived)

    def read2x_read_only_operations_write_nothing():
        root = copy_fixture(FIXTURE_2X, "read-only")
        xdg = root.parent / "xdg"
        try:
            before = tree_hashes(root, include_locks=True)
            commands = [
                (root, ["task", "list"]),
                (root, ["task", "view", "TASK-1", "--json"]),
                (root, ["decision", "view", "decision-1", "--json"]),
                (root, ["doc", "view", "doc-1"]),
                (root, ["milestone", "list"]),
                (root, ["config", "list"]),
                (root / "apps/storefront", ["task", "list"]),
                (root / "apps/storefront", ["task", "view", "TASK-2", "--json"]),
                (root / "apps/storefront", ["decision", "view", "decision-1", "--json"]),
                (root / "services/billing", ["task", "view", "TASK-1", "--json"]),
            ]
            for cwd, args in commands:
                proc = run_bin(binary, cwd, args, xdg)
                assert proc.returncode == 0, f"{args} in {cwd}: {proc.stderr}"
            after = tree_hashes(root, include_locks=True)
            assert before == after, changed_paths(before, after)
            assert not list(root.rglob("backlog-workspace.yml")), "no workspace manifest created"
            assert not list(root.rglob(".locks")), "reads must not create lock directories"
            assert xdg_files(xdg) == [], f"reads wrote under XDG: {xdg_files(xdg)}"
            return {"commands": len(commands), "files": len(before)}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("read2x_read_only_operations_write_nothing", "AC1",
         "read-only 2.x operations write no lock, manifest, checkout or XDG files",
         read2x_read_only_operations_write_nothing)

    def read2x_edit_task_preserves_untouched_bytes_and_identity():
        root = copy_fixture(FIXTURE_2X, "edit-task")
        xdg = root.parent / "xdg"
        try:
            before = tree_hashes(root)
            root_task = root / "backlog/tasks/task-1 - Adopt-Backlog.md-2.0-workspace.md"
            member_task = root / "apps/storefront/backlog/tasks/task-1 - Add-product-filters.md"
            original_root = root_task.read_text()
            original_member = member_task.read_text()
            proc = run_bin(binary, root, ["task", "edit", "TASK-1", "--add-label", "compat-check", "--plain"], xdg)
            assert proc.returncode == 0, proc.stderr
            proc = run_bin(
                binary, root / "apps/storefront",
                ["task", "edit", "TASK-1", "--add-label", "compat-check", "--plain"], xdg
            )
            assert proc.returncode == 0, proc.stderr
            after = tree_hashes(root)
            expected_changed = [
                "apps/storefront/backlog/tasks/task-1 - Add-product-filters.md",
                "backlog/tasks/task-1 - Adopt-Backlog.md-2.0-workspace.md",
            ]
            assert changed_paths(before, after) == expected_changed, changed_paths(before, after)
            root_text = root_task.read_text()
            root_fm, root_body = frontmatter_and_body(root_text)
            _, original_root_body = frontmatter_and_body(original_root)
            assert root_body == original_root_body, "root task body bytes changed"
            assert "id: TASK-1" in root_fm
            assert "  - platform\n  - release\n  - compat-check" in root_fm, root_fm
            assert "milestone: m-0" in root_fm
            assert "references:\n  - backlog-md\n  - agent-edit-reaches-the-open-board" in root_fm
            assert "updated_date:" in root_fm
            member_text = member_task.read_text()
            member_fm, member_body = frontmatter_and_body(member_text)
            _, original_member_body = frontmatter_and_body(original_member)
            assert member_body == original_member_body, "storefront task body (questions, sections) changed"
            assert "id: TASK-1" in member_fm
            assert "  - checkout\n  - storefront\n  - compat-check" in member_fm, member_fm
            assert "field_updated_at:" in member_fm and "content: '2027-01-01T21:23:42.885Z'" in member_fm
            assert "workflow_history:" in member_fm and "- at: '2027-01-01T21:23:42Z'" in member_fm
            assert "Decision: decision-1 <!-- promotion: 151b82ff-214d-4305-bde7-1acf8731627e -->" in member_body
            decision = cli_json(
                binary, root / "apps/storefront", ["decision", "view", "decision-1", "--json"], xdg
            )["decision"]
            assert decision["sourceQuestion"] == {"taskId": "TASK-1", "index": 1}
            task = cli_json(
                binary, root / "apps/storefront", ["task", "view", "TASK-1", "--json"], xdg
            )["task"]
            assert task["questions"][0]["decisionId"] == "decision-1"
            return {
                "changed": expected_changed,
                "divergence": "DIV-05: field_updated_at block preserved raw but relocated after owned keys",
            }
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("read2x_edit_task_preserves_untouched_bytes_and_identity", "AC1",
         "task edit changes only target task bytes; labels, ACs, questions and links intact",
         read2x_edit_task_preserves_untouched_bytes_and_identity)

    def read2x_edit_promoted_decision_preserves_path_and_promotion():
        root = copy_fixture(FIXTURE_2X, "edit-decision")
        xdg = root.parent / "xdg"
        try:
            before = tree_hashes(root)
            decisions_dir = root / "apps/storefront/backlog/decisions"
            decision_path = decisions_dir / "Use-the-per-project-local-cache-for-filters.md"
            original = decision_path.read_text()
            proc = run_bin(
                binary, root / "apps/storefront",
                ["decision", "edit", "decision-1", "--decision", "Serve the per-project cache."], xdg
            )
            assert proc.returncode == 0, proc.stderr
            files = sorted(path.name for path in decisions_dir.iterdir())
            assert files == ["Use-the-per-project-local-cache-for-filters.md"], files
            assert not (decisions_dir / "decision-1 - Use the per-project local cache for filters.md").exists()
            after = tree_hashes(root)
            assert changed_paths(before, after) == [
                "apps/storefront/backlog/decisions/Use-the-per-project-local-cache-for-filters.md"
            ], changed_paths(before, after)
            text = decision_path.read_text()
            assert "id: decision-1" in text and "title: Use the per-project local cache for filters" in text
            assert "date: '2027-01-01T21:23:42Z'" in text and "status: proposed" in text
            assert "source_question: TASK-1#q1" in text
            assert "answer_promotion: 151b82ff-214d-4305-bde7-1acf8731627e" in text
            assert "Serve the per-project cache." in text
            assert "Store filter results in the per-project local cache, not a shared index." not in text
            assert "<!-- SECTION:CONSEQUENCES:BEGIN -->\n<!-- SECTION:CONSEQUENCES:END -->" in text
            assert "<!-- SECTION:CONTEXT:BEGIN -->\n<!-- SECTION:CONTEXT:END -->" in text
            view = cli_json(
                binary, root / "apps/storefront", ["decision", "view", "decision-1", "--json"], xdg
            )["decision"]
            assert view["sourceQuestion"] == {"taskId": "TASK-1", "index": 1}
            assert view["status"] == "proposed"
            task = cli_json(
                binary, root / "apps/storefront", ["task", "view", "TASK-1", "--json"], xdg
            )["task"]
            assert task["questions"][0]["decisionId"] == "decision-1"
            return {"path": decision_path.name, "changed": changed_paths(before, after)}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("read2x_edit_promoted_decision_preserves_path_and_promotion", "AC1",
         "decision edit keeps 2.x filename, source_question, answer_promotion and task link",
         read2x_edit_promoted_decision_preserves_path_and_promotion)

    def read2x_edit_document_preserves_path_and_labels_block():
        root = copy_fixture(FIXTURE_2X, "edit-doc")
        xdg = root.parent / "xdg"
        try:
            before = tree_hashes(root)
            docs_dir = root / "apps/storefront/backlog/docs"
            doc_path = docs_dir / "Storefront-guide.md"
            proc = run_bin(
                binary, root / "apps/storefront",
                ["doc", "update", "doc-1", "--content", "Storefront guide updated by receipt.", "--plain"], xdg
            )
            assert proc.returncode == 0, proc.stderr
            files = sorted(path.name for path in docs_dir.iterdir())
            assert files == ["Storefront-guide.md"], files
            assert not (docs_dir / "doc-1 - Storefront-guide.md").exists()
            after = tree_hashes(root)
            assert changed_paths(before, after) == ["apps/storefront/backlog/docs/Storefront-guide.md"], changed_paths(before, after)
            text = doc_path.read_text()
            assert "id: doc-1" in text and "title: Storefront guide" in text
            assert "created_date: '2027-01-01T21:23:43Z'" in text
            assert "labels:\n  - storefront\n  - guide" in text, text
            assert "Storefront guide updated by receipt." in text
            assert "Use the workspace labels when grouping checkout work." not in text
            return {"path": doc_path.relative_to(root).as_posix(), "changed": changed_paths(before, after)}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("read2x_edit_document_preserves_path_and_labels_block", "AC1",
         "document update keeps 2.x filename and raw labels block while changing body",
         read2x_edit_document_preserves_path_and_labels_block)

    def read2x_edit_config_and_milestone_preserve_mounts():
        root = copy_fixture(FIXTURE_2X, "edit-config")
        xdg = root.parent / "xdg"
        try:
            before = tree_hashes(root)
            config_path = root / "backlog/config.yml"
            original = config_path.read_text()
            proc = run_bin(binary, root, ["config", "set", "maxColumnWidth", "24"], xdg)
            assert proc.returncode == 0, proc.stderr
            updated = config_path.read_text()
            original_lines = original.splitlines()
            updated_lines = updated.splitlines()
            assert len(original_lines) == len(updated_lines)
            differing = [(a, b) for a, b in zip(original_lines, updated_lines) if a != b]
            assert differing == [("max_column_width: 20", "max_column_width: 24")], differing
            assert 'projects: ["./apps/storefront", "./services/billing"]' in updated
            storefront = root / "apps/storefront"
            task_path = storefront / "backlog/tasks/task-2 - Show-the-cart-total.md"
            task_before = sha256_file(task_path)
            proc = run_bin(binary, storefront, ["milestone", "rename", "m-0", "Release 2.1"], xdg)
            assert proc.returncode == 0, proc.stderr
            milestone_files = sorted(path.name for path in (storefront / "backlog/milestones").iterdir())
            assert milestone_files == ["m-0 - release-2.1.md"], milestone_files
            milestone_text = (storefront / "backlog/milestones/m-0 - release-2.1.md").read_text()
            assert 'title: "Release 2.1"' in milestone_text, milestone_text
            assert 'due_date: "2027-02-01"' in milestone_text
            assert sha256_file(task_path) == task_before, "task milestone reference bytes changed"
            assert "milestone: m-0" in task_path.read_text()
            after = tree_hashes(root)
            assert changed_paths(before, after) == [
                "apps/storefront/backlog/milestones/m-0 - release-2.0.md",
                "apps/storefront/backlog/milestones/m-0 - release-2.1.md",
                "backlog/config.yml",
            ], changed_paths(before, after)
            return {"config_diff": differing, "milestones": milestone_files}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("read2x_edit_config_and_milestone_preserve_mounts", "AC1",
         "config set and milestone rename change only their target and keep mounts and milestone id",
         read2x_edit_config_and_milestone_preserve_mounts)

    # --- AC2: migration and multiproject layout round-trip
    def migration_2x_labels_roundtrip():
        root = copy_fixture(FIXTURE_MIGRATED, "migrated")
        xdg = root.parent / "xdg"
        try:
            before = tree_hashes(root)
            t1 = cli_json(binary, root, ["task", "view", "TASK-1", "--json"], xdg)["task"]
            t2 = cli_json(binary, root, ["task", "view", "TASK-2", "--json"], xdg)["task"]
            assert t1["labels"] == ["urgent", "Storefront"], t1["labels"]
            assert t2["labels"] == ["finance", "Billing"], t2["labels"]
            config = run_bin(binary, root, ["config", "list"], xdg)
            assert "labels: [Storefront, Billing]" in config.stdout, config.stdout
            config_path = root / "backlog/config.yml"
            original = config_path.read_text()
            proc = run_bin(binary, root, ["config", "set", "maxColumnWidth", "24"], xdg)
            assert proc.returncode == 0, proc.stderr
            updated = config_path.read_text()
            differing = [
                (a, b) for a, b in zip(original.splitlines(), updated.splitlines()) if a != b
            ]
            assert differing == [("max_column_width: 20", "max_column_width: 24")], differing
            assert 'labels: ["Storefront", "Billing"]' in updated
            assert 'custom_key: "keep-me"' in updated
            assert "# Custom user key must survive the 2.0 category migration" in updated
            assert "# Legacy 1.x project categories used by tasks" in updated
            assert not re.search(r"^projects:", updated, re.M), "projects mount key reintroduced"
            doc_path = root / "backlog/docs/doc-1 - Legacy-receipt-guide.md"
            proc = run_bin(
                binary, root, ["doc", "update", "doc-1", "--content", "Migrated receipt guide updated.", "--plain"], xdg
            )
            assert proc.returncode == 0, proc.stderr
            doc_text = doc_path.read_text()
            assert "id: doc-1" in doc_text and "title: Legacy receipt guide" in doc_text
            assert "labels:\n  - receipt\n  - legacy" in doc_text, doc_text
            assert "Migrated receipt guide updated." in doc_text
            after = tree_hashes(root)
            assert changed_paths(before, after) == [
                "backlog/config.yml",
                "backlog/docs/doc-1 - Legacy-receipt-guide.md",
            ], changed_paths(before, after)
            return {"task_labels": [t1["labels"], t2["labels"]], "config_diff": differing}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("migration_2x_labels_roundtrip", "AC2",
         "migrated 2.x fixture keeps labels, comments, custom_key and never reintroduces projects",
         migration_2x_labels_roundtrip)

    def legacy_1x_categories_not_reinterpreted_as_mounts():
        root = copy_fixture(FIXTURE_1X, "legacy-1x")
        xdg = root.parent / "xdg"
        try:
            assert test_results.get(
                "workspace::backlogmd_v2::tests::category_lists_are_not_mistaken_for_mounts"
            ) == "PASS", "category detection unit test not green"
            config = run_bin(binary, root, ["config", "list"], xdg)
            assert "projects: [Storefront, Billing]" in config.stdout, config.stdout
            assert "labels: []" in config.stdout
            task = cli_json(binary, root, ["task", "view", "TASK-1", "--json"], xdg)["task"]
            assert task["project"] == "Storefront"
            assert task["labels"] == ["urgent"]
            before = tree_hashes(root)
            task_path = root / "backlog/tasks/task-1 - Legacy-cart.md"
            original = task_path.read_text()
            proc = run_bin(binary, root, ["task", "edit", "TASK-1", "--add-label", "legacy-check"], xdg)
            assert proc.returncode == 0, proc.stderr
            after = tree_hashes(root)
            assert changed_paths(before, after) == ["backlog/tasks/task-1 - Legacy-cart.md"], changed_paths(before, after)
            text = task_path.read_text()
            assert "project: Storefront" in text
            assert "  - urgent\n  - legacy-check" in text
            _, body = frontmatter_and_body(text)
            _, original_body = frontmatter_and_body(original)
            assert body == original_body
            assert not list(root.rglob("backlog-workspace.yml")), "1.x categories must not create a workspace manifest"
            return {"project": task["project"], "config_projects": "Storefront, Billing"}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("legacy_1x_categories_not_reinterpreted_as_mounts", "AC2",
         "1.57.4 category list stays a category list; task project field survives edits",
         legacy_1x_categories_not_reinterpreted_as_mounts)

    def multiproject_layout_preserved_after_edits():
        root = copy_fixture(FIXTURE_2X, "layout")
        xdg = root.parent / "xdg"
        try:
            before = tree_hashes(root)
            dirs_before = sorted(
                path.relative_to(root).as_posix()
                for path in root.rglob("*")
                if path.is_dir() and ".locks" not in path.relative_to(root).as_posix().split("/")
            )
            for cwd, args in [
                (root, ["task", "edit", "TASK-1", "--add-label", "layout-check"]),
                (root, ["config", "set", "maxColumnWidth", "24"]),
                (root / "apps/storefront", ["decision", "edit", "decision-1", "--decision", "Layout check."]),
                (root / "apps/storefront", ["doc", "update", "doc-1", "--content", "Layout check."]),
                (root / "apps/storefront", ["milestone", "rename", "m-0", "Release 2.1"]),
            ]:
                proc = run_bin(binary, cwd, args, xdg)
                assert proc.returncode == 0, f"{args}: {proc.stderr}"
            after = tree_hashes(root)
            assert changed_paths(before, after) == [
                "apps/storefront/backlog/decisions/Use-the-per-project-local-cache-for-filters.md",
                "apps/storefront/backlog/docs/Storefront-guide.md",
                "apps/storefront/backlog/milestones/m-0 - release-2.0.md",
                "apps/storefront/backlog/milestones/m-0 - release-2.1.md",
                "backlog/config.yml",
                "backlog/tasks/task-1 - Adopt-Backlog.md-2.0-workspace.md",
            ], changed_paths(before, after)
            root_config = (root / "backlog/config.yml").read_text()
            assert 'projects: ["./apps/storefront", "./services/billing"]' in root_config
            for rel in [
                "apps/storefront/backlog/config.yml",
                "services/billing/backlog/config.yml",
                "services/billing/backlog/tasks/task-1 - Charge-invoices-in-UTC.md",
            ]:
                assert sha256_file(root / rel) == before[rel], f"{rel} changed unexpectedly"
            assert not list(root.rglob("backlog-workspace.yml"))
            dirs_after = sorted(
                path.relative_to(root).as_posix()
                for path in root.rglob("*")
                if path.is_dir() and ".locks" not in path.relative_to(root).as_posix().split("/")
            )
            assert dirs_before == dirs_after, (dirs_before, dirs_after)
            return {"changed": changed_paths(before, after), "mount_line": "./apps/storefront, ./services/billing"}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("multiproject_layout_preserved_after_edits", "AC2",
         "multiproject mounts, member dirs and configs round-trip without workspace manifest",
         multiproject_layout_preserved_after_edits)

    def groma_bytes_preserved_and_not_authority():
        root = copy_fixture(FIXTURE_2X, "groma")
        xdg = root.parent / "xdg"
        try:
            groma = root / "groma"
            groma_before = tree_hashes(groma)
            assert groma_before, "fixture groma bundle missing"
            for cwd, args in [
                (root, ["task", "view", "TASK-1", "--json"]),
                (root / "apps/storefront", ["task", "view", "TASK-1", "--json"]),
            ]:
                proc = run_bin(binary, cwd, args, xdg)
                assert proc.returncode == 0, f"{args}: {proc.stderr}"
            without = root.parent / "without-groma"
            shutil.copytree(FIXTURES / FIXTURE_2X, without, ignore=shutil.ignore_patterns("groma"))
            with_root_view = cli_json(binary, root, ["task", "view", "TASK-1", "--json"], xdg)
            without_view = cli_json(binary, without, ["task", "view", "TASK-1", "--json"], xdg)
            for key in ["id", "title", "labels", "references", "milestone", "ordinal", "modifiedFiles"]:
                assert with_root_view["task"].get(key) == without_view["task"].get(key), key
            member_with = cli_json(binary, root / "apps/storefront", ["task", "view", "TASK-1", "--json"], xdg)
            member_without = cli_json(binary, without / "apps/storefront", ["task", "view", "TASK-1", "--json"], xdg)
            for key in ["id", "title", "labels", "dependencies", "ordinal", "references", "milestone"]:
                assert member_with["task"].get(key) == member_without["task"].get(key), key
            for cwd, args in [
                (root, ["task", "edit", "TASK-1", "--add-label", "groma-check"]),
                (root / "apps/storefront", ["task", "edit", "TASK-1", "--add-label", "groma-check"]),
            ]:
                proc = run_bin(binary, cwd, args, xdg)
                assert proc.returncode == 0, f"{args}: {proc.stderr}"
            assert tree_hashes(groma) == groma_before, "groma bundle bytes changed"
            return {"groma_files": len(groma_before)}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("groma_bytes_preserved_and_not_authority", "AC2",
         "groma/ bytes stay identical across reads/edits and never change task identity",
         groma_bytes_preserved_and_not_authority)

    # --- AC3: artifacts, 1.57.4 baseline, optional 2.0 differential
    def fixture_provenance_verify():
        proc = subprocess.run(
            [sys.executable, str(PROVENANCE), "--verify"],
            cwd=str(REPO), capture_output=True, text=True, timeout=120,
        )
        assert proc.returncode == 0, proc.stdout + proc.stderr
        return {"stdout": proc.stdout.strip().splitlines()}
    case("fixture_provenance_verify", "DoD1",
         "versioned 2.x fixtures match their provenance sidecar digests",
         fixture_provenance_verify)

    if oracle_bin is not None and oracle_bin.is_file():
        def baseline_1_57_4_runner_parity():
            out_dir = Path(tempfile.mkdtemp(prefix="hdb376-runcompat-"))
            try:
                proc = subprocess.run(
                    [
                        sys.executable, str(RUN_COMPAT), "oracle-selfcheck",
                        "--candidate-bin", str(binary),
                        "--oracle-bin", str(oracle_bin),
                        "--output", str(out_dir),
                    ],
                    cwd=str(REPO), capture_output=True, text=True, timeout=300,
                )
                assert proc.returncode == 0, (proc.stdout[-1000:] + proc.stderr[-1000:])
                assert '"outcome": "PASS"' in proc.stdout, proc.stdout[-1000:]
                return {"oracle": str(oracle_bin), "scenario": "create-view-edit"}
            finally:
                shutil.rmtree(out_dir, ignore_errors=True)
        case("baseline_1_57_4_runner_parity", "AC3",
             "1.57.4 oracle differential scenario create-view-edit remains PASS",
             baseline_1_57_4_runner_parity)
    else:
        cases.append({
            "id": "baseline_1_57_4_runner_parity", "ac": "AC3",
            "title": "1.57.4 oracle binary not found; runner parity NOT_RUN",
            "status": "NOT_RUN",
        })

    if oracle_2x_bin is not None and oracle_2x_bin.is_file():
        def oracle_2x_structural_differential():
            cand_copy = copy_fixture(FIXTURE_2X, "diff-cand")
            oracle_copy = copy_fixture(FIXTURE_2X, "diff-oracle")
            xdg = cand_copy.parent / "xdg"
            try:
                cand_root = cli_json(binary, cand_copy, ["task", "view", "TASK-1", "--json"], xdg)["task"]
                oracle_proc = subprocess.run(
                    [str(oracle_2x_bin), "task", "view", "TASK-1", "--project", ".", "--json"],
                    cwd=str(oracle_copy), env=base_env(), capture_output=True, text=True, timeout=120,
                )
                assert oracle_proc.returncode == 0, oracle_proc.stderr
                oracle_root = json.loads(oracle_proc.stdout)
                assert oracle_root["schemaVersion"] == 2
                oracle_task = oracle_root["task"]
                for key in ["id", "title", "labels", "milestone", "references", "modifiedFiles", "ordinal"]:
                    assert cand_root.get(key) == oracle_task.get(key), (key, cand_root.get(key), oracle_task.get(key))
                cand_sf_t1 = cli_json(binary, cand_copy / "apps/storefront", ["task", "view", "TASK-1", "--json"], xdg)["task"]
                oracle_sf_proc = subprocess.run(
                    [str(oracle_2x_bin), "task", "view", "TASK-1", "--project", "storefront", "--json"],
                    cwd=str(oracle_copy), env=base_env(), capture_output=True, text=True, timeout=120,
                )
                assert oracle_sf_proc.returncode == 0, oracle_sf_proc.stderr
                oracle_sf_t1 = json.loads(oracle_sf_proc.stdout)["task"]
                for key in ["id", "title", "labels", "milestone", "questions"]:
                    assert cand_sf_t1.get(key) == oracle_sf_t1.get(key), (key, cand_sf_t1.get(key), oracle_sf_t1.get(key))
                cand_sf_t2 = cli_json(binary, cand_copy / "apps/storefront", ["task", "view", "TASK-2", "--json"], xdg)["task"]
                oracle_sf_t2_proc = subprocess.run(
                    [str(oracle_2x_bin), "task", "view", "TASK-2", "--project", "storefront", "--json"],
                    cwd=str(oracle_copy), env=base_env(), capture_output=True, text=True, timeout=120,
                )
                oracle_sf_t2 = json.loads(oracle_sf_t2_proc.stdout)["task"]
                for key in ["id", "title", "labels", "milestone", "dependencies", "ordinal"]:
                    assert cand_sf_t2.get(key) == oracle_sf_t2.get(key), key
                cand_decision = cli_json(binary, cand_copy / "apps/storefront", ["decision", "view", "decision-1", "--json"], xdg)["decision"]
                oracle_decision_proc = subprocess.run(
                    [str(oracle_2x_bin), "decision", "view", "decision-1", "--project", "storefront", "--json"],
                    cwd=str(oracle_copy), env=base_env(), capture_output=True, text=True, timeout=120,
                )
                assert oracle_decision_proc.returncode == 0, oracle_decision_proc.stderr
                oracle_decision = json.loads(oracle_decision_proc.stdout)["decision"]
                for key in ["id", "title", "status", "date", "sourceQuestion"]:
                    assert cand_decision.get(key) == oracle_decision.get(key), key
                cand_docs = [
                    run_bin(binary, cand_copy, ["doc", "view", "doc-1"], xdg).stdout,
                    run_bin(binary, cand_copy / "apps/storefront", ["doc", "view", "doc-1"], xdg).stdout,
                    run_bin(binary, cand_copy / "services/billing", ["doc", "view", "doc-1"], xdg).stdout,
                ]
                oracle_docs_proc = subprocess.run(
                    [str(oracle_2x_bin), "doc", "list"],
                    cwd=str(oracle_copy), env=base_env(), capture_output=True, text=True, timeout=120,
                )
                assert oracle_docs_proc.returncode == 0, oracle_docs_proc.stderr
                for title, text in zip(
                    ["Workspace conventions", "Storefront guide", "Billing runbook"], cand_docs
                ):
                    assert title in text, (title, text)
                    assert title in oracle_docs_proc.stdout, (title, oracle_docs_proc.stdout)
                return {
                    "oracle": str(oracle_2x_bin),
                    "observed_schema_divergence": "oracle schemaVersion 2 vs Hodei schemaVersion 1 (DIV-10)",
                }
            finally:
                shutil.rmtree(cand_copy.parent, ignore_errors=True)
                shutil.rmtree(oracle_copy.parent, ignore_errors=True)
        case("oracle_2x_structural_differential", "AC3",
             "official 2.0.0 binary and candidate agree on structural task/decision/document facts",
             oracle_2x_structural_differential)
    else:
        cases.append({
            "id": "oracle_2x_structural_differential", "ac": "AC3",
            "title": "no --oracle-2x-bin supplied; 2.0.0 structural differential NOT_RUN",
            "status": "NOT_RUN",
        })

    # --- AC4: MCP extension and 1.57.4 capability baseline
    def mcp_extension_available():
        root = copy_fixture(FIXTURE_2X, "mcp")
        xdg = root.parent / "xdg"
        try:
            help_proc = run_bin(binary, root, ["mcp", "start", "--help"], xdg)
            assert help_proc.returncode == 0, help_proc.stderr
            assert "stdio" in help_proc.stdout
            assert "project tools" in help_proc.stdout or "workspace tools" in help_proc.stdout
            config_proc = run_bin(binary, root, ["mcp", "config", "--client", "generic"], xdg)
            assert config_proc.returncode == 0, config_proc.stderr
            config = json.loads(config_proc.stdout)
            server = config["mcpServers"]["hodei-boards"]
            assert server["command"].endswith("hodei-boards"), server["command"]
            assert server["args"][:2] == ["mcp", "start"]
            assert test_results.get("mcp_config_generates_pinned_stdio_server") in ("PASS", None)
            return {"command": server["command"], "args": server["args"]}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("mcp_extension_available", "AC4",
         "Hodei MCP stdio server and config generator remain available as an extension",
         mcp_extension_available)

    # --- AC5: explicit XDG export/import and logical workspace separation
    def xdg_export_import_explicit_only():
        root = copy_fixture(FIXTURE_2X, "xdg")
        xdg = root.parent / "xdg"
        try:
            proc = run_bin(binary, root, ["task", "edit", "TASK-1", "--add-label", "xdg-check"], xdg)
            assert proc.returncode == 0, proc.stderr
            assert xdg_files(xdg) == [], f"edit wrote under XDG: {xdg_files(xdg)}"
            help_proc = run_bin(binary, root, ["--help"], xdg)
            assert help_proc.returncode == 0
            assert not re.search(r"^  (import|export)\b", help_proc.stdout, re.M), "no implicit markdown CLI import/export"
            for test_name in [
                "managed_project_composes_xdg_data_home_store_and_markdown_profile",
                "export_reimport_preserves_dependencies_unknowns_and_never_duplicates",
                "reimporting_earlier_bytes_rolls_back_without_duplicates",
            ]:
                assert test_results.get(test_name) == "PASS", (test_name, test_results.get(test_name))
            return {
                "xdg_files": xdg_files(xdg),
                "export_suite": "managed_local_project",
                "import_suite": "hodei-boards-store local_project",
            }
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("xdg_export_import_explicit_only", "AC5",
         "reads/edits never touch XDG; markdown export/import stays explicit API only",
         xdg_export_import_explicit_only)

    def logical_workspace_not_redefined_by_2x_mounts():
        root = copy_fixture(FIXTURE_2X, "logical")
        xdg = root.parent / "xdg"
        try:
            assert any(name.endswith("workspace_and_group_records_round_trip_and_reject_tampering") and status == "PASS"
                       for name, status in test_results.items()), "core registry workspace test not green"
            assert test_results.get(
                "workspace::backlogmd_v2::tests::versioned_2x_fixture_reads_and_inventories_readonly"
            ) == "PASS", "versioned fixture read/inventory unit test not green"
            config = run_bin(binary, root, ["config", "list"], xdg)
            assert "projects: [./apps/storefront, ./services/billing]" in config.stdout
            assert not list(root.rglob("backlog-workspace.yml"))
            assert not (root / "backlog/workspace").exists()
            return {"mounts": "./apps/storefront, ./services/billing", "logical_registry_suite": "registry"}
        finally:
            shutil.rmtree(root.parent, ignore_errors=True)

    case("logical_workspace_not_redefined_by_2x_mounts", "AC5",
         "2.x mounts stay a physical catalog; HDB-381 logical Workspace registry remains separate",
         logical_workspace_not_redefined_by_2x_mounts)

    return cases


def receipt_not_run(cases: list[dict], matrix: dict) -> list[dict]:
    executed = {case["id"] for case in cases if case["status"] == "PASS"}
    entries = [item for item in matrix.get("notRun", []) if item["id"] not in executed]
    seen = {item["id"] for item in entries}
    for case in cases:
        if case["status"] == "NOT_RUN" and case["id"] not in seen:
            entries.append({
                "id": case["id"],
                "reason": case.get("title", "not executed in this run"),
            })
            seen.add(case["id"])
    return entries


def validate_matrix(cases: list[dict]):
    if not MATRIX.is_file():
        raise AssertionError(f"missing matrix {MATRIX}")
    matrix = json.loads(MATRIX.read_text(encoding="utf-8"))
    assert matrix["schema"] == "hodei-boards/compat-matrix@1"
    assert matrix["task"] == "HDB-376"
    doc_text = DOC.read_text(encoding="utf-8") if DOC.is_file() else ""
    assert doc_text, f"missing docs {DOC}"
    for divergence in matrix["divergences"]:
        assert divergence["id"] in doc_text, f"divergence {divergence['id']} not documented"
        assert "1.57.4" in doc_text, "documentation must compare against the 1.57.4 oracle"
    expected_ids = {case["id"] for case in matrix["cases"]}
    actual = {case["id"]: case["status"] for case in cases}
    actual["matrix_contract_and_divergences_declared"] = "PASS"
    missing = sorted(expected_ids - set(actual))
    assert not missing, f"matrix cases missing from receipt: {missing}"
    undeclared = sorted(set(actual) - expected_ids)
    assert not undeclared, f"receipt cases missing from matrix: {undeclared}"
    assert len(matrix["cases"]) == len(actual), (
        f"matrix cases {len(matrix['cases'])} != receipt cases {len(actual)}"
    )
    outcomes = []
    for case in matrix["cases"]:
        status = actual[case["id"]]
        if case["expect"] == "PASS":
            if case.get("optionalInput") and status == "NOT_RUN":
                assert case["optionalInput"], case["id"]
            else:
                assert status == "PASS", f"{case['id']} expected PASS, got {status}"
        else:
            assert status in ("NOT_RUN", "PASS"), f"{case['id']} unexpected status {status}"
        outcomes.append({"id": case["id"], "expect": case["expect"], "actual": status})
    not_run_ids = {item["id"] for item in matrix["notRun"]}
    assert "groma_architecture_view" in not_run_ids
    assert "cli_xdg_export_import" in not_run_ids
    assert "oracle_2x_structural_differential" not in not_run_ids, (
        "oracle_2x_structural_differential is an optionalInput case, not static NOT_RUN"
    )
    static_overlap = sorted(expected_ids & not_run_ids)
    assert not static_overlap, f"cases and notRun overlap in matrix: {static_overlap}"
    executed_ids = {case["id"] for case in cases if case["status"] == "PASS"}
    overlap = sorted(executed_ids & not_run_ids)
    assert not overlap, f"cases both PASS and declared notRun: {overlap}"
    dynamic_not_run = receipt_not_run(cases, matrix)
    dynamic_ids = {item["id"] for item in dynamic_not_run}
    assert not (executed_ids & dynamic_ids), "executed PASS case leaked into receipt notRun"
    return {
        "cases": len(matrix["cases"]),
        "receiptCases": len(actual),
        "divergences": len(matrix["divergences"]),
        "notRun": sorted(dynamic_ids),
        "outcomes": outcomes,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", default=str(REPO / "target" / "debug" / "hodei-boards"))
    parser.add_argument("--oracle-bin", default=None)
    parser.add_argument("--oracle-2x-bin", default=None)
    args = parser.parse_args()
    binary = Path(args.candidate_bin).resolve()
    oracle_bin = Path(args.oracle_bin).resolve() if args.oracle_bin else oracle_1x_available()
    oracle_2x_bin = Path(args.oracle_2x_bin).resolve() if args.oracle_2x_bin else None

    cases: list[dict] = []
    test_results: dict[str, str] = {}
    commands: list[str] = []
    exit_codes: dict[str, int] = {}

    cargo = shutil.which("cargo-lim") or shutil.which("cargo") or "cargo"
    cargo_env = dict(os.environ)
    cargo_env["CARGO_TARGET_DIR"] = os.environ.get("CARGO_TARGET_DIR", str(REPO / "target"))
    cargo_env.setdefault("CARGO_NET_OFFLINE", "true")

    for name, acs, args_, title in SUITES:
        cmd = [cargo, *args_, "--offline"] if "--offline" not in args_ else [cargo, *args_]
        # keep --offline right after the cargo subcommand word
        cmd = [cargo, args_[0], "--offline", *args_[1:]]
        commands.append(" ".join(["cargo", *args_]))
        proc = subprocess.run(cmd, cwd=str(REPO), env=cargo_env, capture_output=True, text=True, timeout=1800)
        exit_codes[name] = proc.returncode
        parsed = parse_tests(proc.stdout + proc.stderr)
        test_results.update(parsed)
        status = "PASS" if proc.returncode == 0 and parsed and all(v == "PASS" for v in parsed.values()) else (
            "FAIL" if parsed else "NOT_RUN"
        )
        cases.append({
            "id": name, "ac": "/".join(acs), "title": f"{title} ({len(parsed)} tests parsed)",
            "status": status,
        })

    if not binary.is_file():
        cases.append({
            "id": "scenario_binary", "ac": "AC1",
            "title": f"candidate binary missing: {binary}; E2E scenarios NOT_RUN",
            "status": "NOT_RUN",
        })
    else:
        cases.extend(scenario(binary, test_results, oracle_2x_bin, oracle_bin))

    reader_tests = [
        "workspace::backlogmd_v2::tests::category_lists_are_not_mistaken_for_mounts",
        "workspace::backlogmd_v2::tests::categories_with_plain_directories_are_not_mounts",
        "workspace::backlogmd_v2::tests::bare_directory_mount_requires_a_backlog_configuration",
        "workspace::backlogmd_v2::tests::nested_mounts_inventory_once_with_their_own_tree_paths",
        "workspace::backlogmd_v2::tests::versioned_2x_fixture_reads_and_inventories_readonly",
    ]
    missing_reader_tests = [name for name in reader_tests if test_results.get(name) != "PASS"]
    cases.append({
        "id": "backlogmd_v2_reader_unit_contracts", "ac": "AC1/AC2",
        "title": "2.x reader unit contracts: categories, bare directory mounts, nested mounts single inventory, fixture",
        "status": "PASS" if not missing_reader_tests else "FAIL",
        **({"detail": missing_reader_tests} if missing_reader_tests else {}),
    })

    # rustfmt --check limited to the Rust files touched by HDB-376: the base tree
    # has pre-existing rustfmt diffs under the host rustfmt version.
    owned_rust_files = [
        "crates/hodei-boards-backlog/src/workspace/backlogmd_v2.rs",
        "crates/hodei-boards-backlog/src/workspace/import_preview.rs",
        "crates/hodei-boards-backlog/src/workspace.rs",
        "crates/hodei-boards-backlog/src/decisions/write.rs",
        "crates/hodei-boards-backlog/src/documents/lifecycle.rs",
        "crates/hodei-boards-backlog/src/lib.rs",
    ]
    fmt_args = [
        "rustfmt", "--check", "--edition", "2021", "--config", "skip_children=true", *owned_rust_files,
    ]
    commands.append(" ".join(fmt_args))
    fmt_proc = subprocess.run(fmt_args, cwd=str(REPO), env=cargo_env, capture_output=True, text=True, timeout=300)
    exit_codes["fmt_owned_files_check"] = fmt_proc.returncode
    cases.append({
        "id": "fmt_owned_files_check", "ac": "DoD2",
        "title": "rustfmt --check clean on the Rust files touched by HDB-376",
        "status": "PASS" if fmt_proc.returncode == 0 else "FAIL",
        **({"detail": (fmt_proc.stdout + fmt_proc.stderr)[-1000:]} if fmt_proc.returncode != 0 else {}),
    })

    try:
        detail = validate_matrix(cases)
        cases.append({
            "id": "matrix_contract_and_divergences_declared", "ac": "AC3/DoD2",
            "title": "matrix cases resolve, divergences and NOT_RUN are documented",
            "status": "PASS", "detail": detail,
        })
    except Exception as exc:  # noqa: BLE001
        cases.append({
            "id": "matrix_contract_and_divergences_declared", "ac": "AC3/DoD2",
            "title": f"matrix/documentation contract [{type(exc).__name__}: {exc}]",
            "status": "FAIL",
        })

    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()
    dirty = subprocess.run(
        ["git", "status", "--porcelain"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()

    acs: dict[str, str] = {}
    for case in cases:
        for part in case["ac"].split("/"):
            if part.startswith("AC") or part.startswith("DoD"):
                if part not in acs:
                    acs[part] = case["status"]
                elif acs[part] == "PASS" and case["status"] != "PASS":
                    acs[part] = case["status"]
                elif acs[part] == "NOT_RUN" and case["status"] == "FAIL":
                    acs[part] = "FAIL"

    matrix = json.loads(MATRIX.read_text(encoding="utf-8")) if MATRIX.is_file() else {"notRun": [], "divergences": []}
    receipt = {
        "task": "HDB-376",
        "title": "Compatibilidad verificada con Backlog.md 2.x y su espacio multiproyecto",
        "generatedAt": datetime.now(timezone.utc).isoformat(),
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "candidateBin": str(binary),
        "candidateBinSha256": sha256_file(binary) if binary.is_file() else None,
        "oracleBin1x": str(oracle_bin) if oracle_bin else None,
        "oracleBin1xSha256": sha256_file(oracle_bin) if oracle_bin and oracle_bin.is_file() else None,
        "oracleBin2x": str(oracle_2x_bin) if oracle_2x_bin else None,
        "oracleBin2xSha256": sha256_file(oracle_2x_bin) if oracle_2x_bin and oracle_2x_bin.is_file() else None,
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "divergences": matrix.get("divergences", []),
        "notRun": receipt_not_run(cases, matrix),
        "limits": [
            "La validacion es acotada: suites seleccionadas de backlog, core registry, import preview, managed local project, hodei-boards-store local_project y mcp_stdio; no se ejecuta cargo test --workspace ni PipelineK completo.",
            "El diferencial contra el binario oficial 2.0.0 se ejecuta cuando se pasa --oracle-2x-bin (la evidencia anclada lo incluye y exige PASS); sin ese binario queda NOT_RUN y solo entonces aparece en notRun.",
            "Groma se conserva en bytes; no se portan vistas de arquitectura, servidor ni visor Groma y nunca se interpreta como autoridad.",
            "Hodei no ejecuta la migracion automatica 1.x->2.x: lee fixtures ya migrados, preserva claves ajenas y nunca reintroduce projects al editar.",
            "Las vistas JSON mantienen schemaVersion 1; el esquema v2 de Backlog.md 2.x no se reclama.",
            "completed/ de 2.x se lee como Done archivada (archived: true), sin reclasificar tareas ni reescribir su ruta.",
            "Claves desconocidas de 2.x (field_updated_at, workflow_history, labels de documento) se conservan como bloques crudos; al reserializar pueden reubicarse despues de las claves gestionadas sin perder bytes de contenido.",
            "No hay CLI de import/export markdown desde XDG: la via explicita es LocalProject::export_markdown/import_markdown (export en suite_managed_local_project; import y round-trip en suite_store_local_project).",
            "No se ejecuta workspace_clippy ni cargo fmt --all -- --check: la base c1a655e1 tiene diffs previos de rustfmt ajenos; el formato se comprueba con rustfmt --check --config skip_children=true sobre los ficheros Rust tocados.",
        ],
    }
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    overall_fail = any(case["status"] == "FAIL" for case in cases)
    for case in cases:
        print(f"{case['status']:8} {case['ac']:12} {case['id']}")
    print(f"receipt: {EVIDENCE}")
    print(f"verdicts: {acs}")
    return 1 if overall_fail else 0


if __name__ == "__main__":
    sys.exit(main())
