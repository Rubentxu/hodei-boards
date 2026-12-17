#!/usr/bin/env python3
"""Reproducible HDB-9 (PAR-05) receipt for the task/draft lifecycle.

Runs every compat/scenarios/hdb9-*.json differential scenario against the
pinned Backlog.md oracle and a candidate binary, then exercises three extra
cases that need controlled setup:

* local Git worktrees read through the candidate GitPort (ID reservation and
  the filesystem_only gate, compared step by step with the oracle);
* a cleanup write failure (read-only archive directory) proving the candidate
  fails closed, keeps the single valid copy and names the effects already
  applied;
* PAR-05 inventory coverage: every node, alias, plain/JSON flag and error
  surface in compat/parity/surfaces.json has scenario coverage.

It never downloads anything and works only in temporary directories.
"""

from __future__ import annotations

import argparse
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

RUNNER_DIR = Path(__file__).resolve().parent
REPO_ROOT = RUNNER_DIR.parents[1]
sys.path.insert(0, str(RUNNER_DIR))

import run_compat  # noqa: E402

FIXTURES = REPO_ROOT / "compat" / "fixtures"
SCENARIO_DIR = REPO_ROOT / "compat" / "scenarios"
SURFACES = REPO_ROOT / "compat" / "parity" / "surfaces.json"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-9" / "receipt.json"
TIMESTAMP_RE = re.compile(
    r"\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2}(?:[.,]\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?)?\b"
)
CONFIG_TEMPLATE = """project_name: "Compat Fixture"
default_status: "To Do"
statuses: ["To Do", "In Progress", "Done"]
labels: []
date_format: "yyyy-mm-dd"
max_column_width: 20
default_editor: '/usr/bin/msedit'
auto_open_browser: true
default_port: 6420
browser_hostname: "127.0.0.1"
remote_operations: false
auto_commit: false
filesystem_only: true
bypass_git_hooks: false
check_active_branches: false
active_branch_days: 30
task_prefix: "task"
"""

LIMITATIONS = [
    "El auto-commit Git (mensajes backlog: ...) no forma parte de este corte: corresponde a PAR-07/HDB-12. Archive, restore, delete, promote y demote solo mueven y reescriben ficheros; los escenarios usan git.init=false.",
    "La reserva de IDs a traves del puerto Git lee solo worktrees locales (git worktree list --porcelain) y nombres de fichero en tasks, archive/tasks y completed. La lectura entre ramas/remotos y la ausencia global de conflictos quedan para PAR-07/PAR-08; el recibo acredita paridad con el oraculo para worktrees locales y el gate filesystem_only.",
    "Los locks de Rust son fail-closed y no reclaman locks obsoletos (HDB-5); los escenarios de contencion preparan locks frescos con fixture_prepare. La interoperabilidad cruzada de locks esta registrada en compat/evidence/hdb-5/lock-interop.json.",
    "Los textos de --help de task y draft siguen el estilo conciso del producto y no replican literalmente la ayuda de commander del oraculo; los canales de los escenarios no comparan invocaciones --help.",
    "draft view de un ID inexistente devuelve codigo 0 con aviso en stderr, igual que el oraculo en el corte fijado.",
    "El fallo intermedio de cleanup se demuestra con un directorio archive/tasks sin permiso de escritura. El oraculo falla con un error crudo de filesystem (EACCES) y no enumera efectos ya aplicados; el candidato, por AC5 de HDB-9, devuelve exito 1 e identifica los registros ya limpiados sin perder el unico ejemplar valido.",
    "Las superficies MCP/HTTP y la UI de drafts no forman parte de este recibo (PAR-12/PAR-13/PAR-14).",
    "La perdida de ownership de locks durante delete, demote, promote, archive y restore se verifica con tests unitarios deterministas del crate hodei-boards-backlog (lifecycle::fencing_tests); el recibo no reproduce carreras entre procesos.",
]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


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


def candidate_version(candidate_bin: str) -> str | None:
    try:
        result = subprocess.run(
            [candidate_bin, "--version"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            timeout=10,
        )
        return result.stdout.strip() if result.returncode == 0 else None
    except Exception:  # pragma: no cover - lab attribution only
        return None


def clean_env() -> dict[str, str]:
    env = dict(os.environ)
    env.update({"NO_COLOR": "1", "TZ": "UTC", "LC_ALL": "C.UTF-8"})
    env.pop("BACKLOG_CWD", None)
    return env


def run_prog(program: str, cwd: Path, args: list[str]) -> dict[str, Any]:
    completed = subprocess.run(
        [program, *args],
        cwd=cwd,
        capture_output=True,
        text=True,
        timeout=60,
        env=clean_env(),
    )
    return {
        "exit_code": completed.returncode,
        "stdout": completed.stdout,
        "stderr": completed.stderr,
    }


def normalize_text(text: str, replacements: list[tuple[str, str]]) -> str:
    for old, new in replacements:
        if old:
            text = text.replace(old, new)
    return TIMESTAMP_RE.sub("<TIMESTAMP>", text)


def write_task(project: Path, relative: str, content: str) -> None:
    path = project / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")


def worktree_project(base: Path, fixture: Path) -> tuple[Path, Path, dict[str, Any]]:
    project = base / "project"
    shutil.copytree(fixture, project)
    (project / "backlog" / "config.yml").write_text(CONFIG_TEMPLATE, encoding="utf-8")

    def git(*args: str) -> subprocess.CompletedProcess[str]:
        completed = subprocess.run(
            ["git", *args],
            cwd=project,
            capture_output=True,
            text=True,
            timeout=60,
            env=clean_env(),
        )
        if completed.returncode != 0:
            raise RuntimeError(f"git {' '.join(args)} failed: {completed.stderr}")
        return completed

    git("init", "-q", "-b", "main")
    git("config", "user.name", "Hodei Receipt")
    git("config", "user.email", "receipt@example.invalid")
    git("add", "-A")
    git("commit", "-q", "-m", "chore(test): baseline")
    worktree = base / "sibling"
    git("worktree", "add", "-q", str(worktree), "-b", "sibling-branch")
    write_task(
        worktree,
        "backlog/tasks/task-5 - Worktree Five.md",
        "---\nid: TASK-5\ntitle: Worktree Five\nstatus: To Do\n---\n",
    )
    write_task(
        worktree,
        "backlog/archive/tasks/task-9 - Worktree Archived.md",
        "---\nid: TASK-9\ntitle: Worktree Archived\nstatus: Done\n---\n",
    )
    listing = git("worktree", "list", "--porcelain").stdout
    return project, worktree, {"worktree_listing": listing, "git": git}


def exercise_worktree(
    label: str,
    binary: str,
    root: Path,
    fixture: Path,
) -> dict[str, Any]:
    base = root / f"worktree-{label}"
    project, worktree, meta = worktree_project(base, fixture)
    steps: list[dict[str, Any]] = []

    def step(name: str, args: list[str]) -> dict[str, Any]:
        result = run_prog(binary, project, args)
        steps.append({"name": name, "args": args, **result})
        return result

    step("gate-on-create", ["task", "create", "Gate On"])
    config_path = project / "backlog" / "config.yml"
    config_text = config_path.read_text(encoding="utf-8")
    config_path.write_text(
        config_text.replace("filesystem_only: true", "filesystem_only: false"),
        encoding="utf-8",
    )
    step("gate-off-create", ["task", "create", "Gate Off"])
    step("draft-create", ["draft", "create", "Draft Promote"])
    step("draft-promote", ["draft", "promote", "1"])
    step("task-list", ["task", "list", "--plain", "--sort", "id"])

    replacements = [
        (str(worktree), "<WORKTREE>"),
        (str(project), "<PROJECT>"),
    ]
    normalized_steps = [
        {
            "name": entry["name"],
            "args": entry["args"],
            "exit_code": entry["exit_code"],
            "stdout": normalize_text(entry["stdout"], replacements),
            "stderr": normalize_text(entry["stderr"], replacements),
        }
        for entry in steps
    ]
    task_files = sorted(
        path.relative_to(project).as_posix()
        for path in (project / "backlog" / "tasks").glob("*.md")
    )
    archived_files = sorted(
        path.relative_to(project).as_posix()
        for path in (project / "backlog" / "archive" / "tasks").glob("*.md")
    )
    listing = normalize_text(meta["worktree_listing"], replacements)
    registered = [line for line in listing.splitlines() if line.startswith("worktree ")]
    # Remove the sibling worktree before the temporary root is deleted.
    try:
        meta["git"]("worktree", "remove", "--force", str(worktree))
    except Exception:
        pass
    return {
        "label": label,
        "steps": normalized_steps,
        "task_files": task_files,
        "archived_task_files": archived_files,
        "worktrees_registered": len(registered),
    }


def worktree_case(candidate_bin: str, oracle_bin: str, root: Path) -> dict[str, Any]:
    fixture = FIXTURES / "hdb9-id-reuse"
    oracle = exercise_worktree("oracle", oracle_bin, root, fixture)
    candidate = exercise_worktree("candidate", candidate_bin, root, fixture)
    oracle_steps = {entry["name"]: entry for entry in oracle["steps"]}
    candidate_steps = {entry["name"]: entry for entry in candidate["steps"]}
    expected_files = [
        "backlog/tasks/task-1 - Keeps.md",
        "backlog/tasks/task-2 - Gives.md",
        "backlog/tasks/task-3 - Gate-On.md",
        "backlog/tasks/task-10 - Gate-Off.md",
        "backlog/tasks/task-11 - Draft-Promote.md",
    ]
    checks = [
        {
            "id": "worktree-registered-and-readable",
            "ok": oracle["worktrees_registered"] == 2 and candidate["worktrees_registered"] == 2,
        },
        {
            "id": "oracle-and-candidate-outputs-match",
            "ok": oracle["steps"] == candidate["steps"],
        },
        {
            "id": "gate-on-ignores-worktree-ids",
            "ok": oracle_steps["gate-on-create"]["exit_code"] == 0
            and candidate_steps["gate-on-create"]["exit_code"] == 0
            and "backlog/tasks/task-3 - Gate-On.md" in oracle["task_files"]
            and "backlog/tasks/task-3 - Gate-On.md" in candidate["task_files"]
            and "TASK-10" not in oracle_steps["gate-on-create"]["stdout"]
            and "TASK-10" not in candidate_steps["gate-on-create"]["stdout"],
        },
        {
            "id": "gate-off-reserves-worktree-ids",
            "ok": oracle_steps["gate-off-create"]["exit_code"] == 0
            and candidate_steps["gate-off-create"]["exit_code"] == 0
            and "backlog/tasks/task-10 - Gate-Off.md" in oracle["task_files"]
            and "backlog/tasks/task-10 - Gate-Off.md" in candidate["task_files"],
        },
        {
            "id": "draft-promote-reserves-worktree-ids",
            "ok": oracle_steps["draft-promote"]["exit_code"] == 0
            and candidate_steps["draft-promote"]["exit_code"] == 0
            and "backlog/tasks/task-11 - Draft-Promote.md" in oracle["task_files"]
            and "backlog/tasks/task-11 - Draft-Promote.md" in candidate["task_files"],
        },
        {
            "id": "task-files-match-oracle",
            "ok": oracle["task_files"] == candidate["task_files"]
            and oracle["task_files"] == sorted(expected_files),
        },
    ]
    return {
        "id": "worktree_id_reuse_git_port",
        "checks": checks,
        "observed": {"oracle": oracle, "candidate": candidate},
    }


def partial_delete_case(candidate_bin: str, root: Path) -> dict[str, Any]:
    project = root / "partial-delete"
    for relative in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
    ]:
        (project / relative).mkdir(parents=True, exist_ok=True)
    (project / "backlog/config.yml").write_text(CONFIG_TEMPLATE, encoding="utf-8")
    write_task(
        project,
        "backlog/archive/tasks/task-1 - Target.md",
        "---\nid: TASK-1\ntitle: Target\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nTarget.\n",
    )
    write_task(
        project,
        "backlog/tasks/task-2 - Active Dependent.md",
        "---\nid: TASK-2\ntitle: Active Dependent\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nActive dependent.\n",
    )
    write_task(
        project,
        "backlog/archive/tasks/task-3 - Archived Dependent.md",
        "---\nid: TASK-3\ntitle: Archived Dependent\nstatus: Done\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nArchived dependent.\n",
    )
    archive_dir = project / "backlog" / "archive" / "tasks"
    archive_dir.chmod(0o555)
    try:
        failed = run_prog(candidate_bin, project, ["task", "delete", "1"])
    finally:
        archive_dir.chmod(0o755)
    target_path = archive_dir / "task-1 - Target.md"
    active_text = (project / "backlog/tasks/task-2 - Active Dependent.md").read_text(
        encoding="utf-8"
    )
    archived_text = (
        archive_dir / "task-3 - Archived Dependent.md"
    ).read_text(encoding="utf-8")
    error_text = normalize_text(failed["stderr"], [(str(project), "<PROJECT>")])
    error_text = re.sub(r"\.\d{5,}\.\d{10,}\.tmp", ".<TMP>", error_text)
    target_preserved = target_path.exists()
    retry = run_prog(candidate_bin, project, ["task", "delete", "1"])
    final_archived = (
        archive_dir / "task-3 - Archived Dependent.md"
    ).read_text(encoding="utf-8")
    checks = [
        {
            "id": "delete-fails-without-false-success",
            "ok": failed["exit_code"] != 0,
        },
        {
            "id": "delete-reports-applied-cleanup",
            "ok": "Cleaning references to TASK-1 failed at TASK-3" in error_text
            and "references were already removed from TASK-2" in error_text,
        },
        {
            "id": "delete-keeps-target-copy",
            "ok": target_preserved,
        },
        {
            "id": "delete-keeps-applied-cleanup",
            "ok": "TASK-1" not in active_text and "TASK-1" in archived_text,
        },
        {
            "id": "delete-retry-completes",
            "ok": retry["exit_code"] == 0
            and not target_path.exists()
            and "TASK-1" not in final_archived,
        },
    ]
    return {
        "id": "partial_cleanup_failure_delete",
        "checks": checks,
        "observed": {
            "failed_exit_code": failed["exit_code"],
            "stderr": error_text,
            "target_preserved": target_preserved,
            "retry_exit_code": retry["exit_code"],
        },
    }


def partial_demote_case(candidate_bin: str, root: Path) -> dict[str, Any]:
    project = root / "partial-demote"
    for relative in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
    ]:
        (project / relative).mkdir(parents=True, exist_ok=True)
    (project / "backlog/config.yml").write_text(CONFIG_TEMPLATE, encoding="utf-8")
    write_task(
        project,
        "backlog/tasks/task-1 - Target.md",
        "---\nid: TASK-1\ntitle: Target\nstatus: In Progress\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nreferences: [TASK-1, https://example.invalid/keep]\n---\n\n## Description\n\nTarget.\n",
    )
    write_task(
        project,
        "backlog/archive/tasks/task-3 - Archived Dependent.md",
        "---\nid: TASK-3\ntitle: Archived Dependent\nstatus: Done\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nArchived dependent.\n",
    )
    archive_dir = project / "backlog" / "archive" / "tasks"
    archive_dir.chmod(0o555)
    try:
        failed = run_prog(candidate_bin, project, ["task", "demote", "1"])
    finally:
        archive_dir.chmod(0o755)
    error_text = normalize_text(failed["stderr"], [(str(project), "<PROJECT>")])
    task_path = project / "backlog/tasks/task-1 - Target.md"
    draft_path = project / "backlog/drafts/draft-1 - Target.md"
    draft_text = draft_path.read_text(encoding="utf-8") if draft_path.exists() else ""
    archived_text = (
        archive_dir / "task-3 - Archived Dependent.md"
    ).read_text(encoding="utf-8")
    checks = [
        {
            "id": "demote-fails-without-false-success",
            "ok": failed["exit_code"] != 0,
        },
        {
            "id": "demote-reports-created-draft",
            "ok": "Task TASK-1 was demoted to DRAFT-1, but cleaning references failed"
            in error_text,
        },
        {
            "id": "demote-keeps-only-copy-in-drafts",
            "ok": not task_path.exists()
            and draft_path.exists()
            and "id: DRAFT-1" in draft_text
            and "status: In Progress" in draft_text
            and "TASK-1" not in draft_text
            and "https://example.invalid/keep" in draft_text,
        },
        {
            "id": "demote-keeps-pending-dependent-link",
            "ok": "TASK-1" in archived_text,
        },
    ]
    return {
        "id": "partial_cleanup_failure_demote",
        "checks": checks,
        "observed": {
            "failed_exit_code": failed["exit_code"],
            "stderr": error_text,
            "draft_exists": draft_path.exists(),
            "task_exists": task_path.exists(),
        },
    }


def inventory_case() -> dict[str, Any]:
    surfaces = json.loads(SURFACES.read_text(encoding="utf-8"))
    nodes = [
        node
        for node in surfaces["cli"]["nodes"]
        if node.get("owner") == "PAR-05"
    ]
    flows = [
        flow
        for flow in surfaces.get("flows", [])
        if flow.get("owner") == "PAR-05"
    ]
    scenario_steps: list[dict[str, Any]] = []
    for scenario_path in sorted(SCENARIO_DIR.glob("hdb9-*.json")):
        scenario = json.loads(scenario_path.read_text(encoding="utf-8"))
        for step in scenario["steps"]:
            args = list(step["args"])
            normalized = [
                "task" if index == 0 and value == "tasks" else value
                for index, value in enumerate(args)
            ]
            scenario_steps.append(
                {
                    "scenario": scenario["id"],
                    "name": step["name"],
                    "args": args,
                    "normalized": normalized,
                }
            )
    records = []
    for node in nodes:
        path = node["path"]
        matched = [
            entry
            for entry in scenario_steps
            if entry["normalized"][: len(path)] == path
        ]
        flags = sorted(
            {
                flag
                for option in node.get("options", [])
                for flag in option.get("flags", [])
            }
        )
        scenarios = sorted({entry["scenario"] for entry in matched})
        covered_plain = any("--plain" in entry["args"] for entry in matched)
        covered_json = any("--json" in entry["args"] for entry in matched)
        error_steps = [
            entry["name"]
            for entry in matched
            if entry["scenario"] == "hdb9-cli-errors"
            and not entry["name"].endswith("-final")
        ]
        records.append(
            {
                "id": node["id"],
                "path": path,
                "aliases": node.get("aliases", []),
                "hidden": node.get("hidden", False),
                "declared_flags": flags,
                "declared_plain": "--plain" in flags,
                "declared_json": "--json" in flags,
                "scenarios": scenarios,
                "covered_plain": covered_plain,
                "covered_json": covered_json,
                "error_steps": error_steps,
            }
        )
    alias_steps = [
        entry for entry in scenario_steps if entry["args"] and entry["args"][0] == "tasks"
    ]
    expected_ids = {
        "CLI-task-archive",
        "CLI-task-delete",
        "CLI-task-restore",
        "CLI-task-demote",
        "CLI-draft",
        "CLI-draft-list",
        "CLI-draft-create",
        "CLI-draft-edit",
        "CLI-draft-archive",
        "CLI-draft-promote",
        "CLI-draft-view",
        "CLI-TASK-COMPLETE-HIDDEN",
    }
    task_node = next(
        (node for node in surfaces["cli"]["nodes"] if node["id"] == "CLI-task"),
        None,
    )
    node_by_id = {node["id"]: node for node in nodes}
    surface_ids = set(node_by_id)
    limitations_well_formed = (
        isinstance(LIMITATIONS, list)
        and len(LIMITATIONS) > 0
        and all(isinstance(item, str) and item.strip() for item in LIMITATIONS)
        and len(set(LIMITATIONS)) == len(LIMITATIONS)
    )
    inventory_matches_surfaces = all(
        record["path"] == node_by_id[record["id"]]["path"]
        and record["aliases"] == node_by_id[record["id"]].get("aliases", [])
        and record["declared_flags"]
        == sorted(
            {
                flag
                for option in node_by_id[record["id"]].get("options", [])
                for flag in option.get("flags", [])
            }
        )
        for record in records
    )
    observed_statuses = {"RUNTIME_OBSERVED", "SOURCE_OBSERVED"}
    checks = [
        {
            "id": "inventory-lists-all-par05-nodes",
            "ok": {record["id"] for record in records} == expected_ids
            and len(records) == len(expected_ids),
        },
        {
            "id": "par05-flows-present",
            "ok": {flow["id"] for flow in flows} >= {
                "FLOW-drafts-lifecycle",
                "FLOW-archive-delete",
            },
        },
        {
            "id": "every-node-has-scenario-step",
            "ok": all(record["scenarios"] for record in records),
        },
        {
            "id": "declared-plain-json-flags-exercised",
            "ok": all(
                (not record["declared_plain"] or record["covered_plain"])
                and (not record["declared_json"] or record["covered_json"])
                for record in records
            ),
        },
        {
            "id": "every-node-has-error-step",
            "ok": all(record["error_steps"] for record in records),
        },
        {
            "id": "task-alias-represented-and-exercised",
            "ok": task_node is not None
            and "tasks" in task_node.get("aliases", [])
            and any(entry["args"][:2] == ["tasks", "archive"] for entry in alias_steps)
            and any(entry["args"][:2] == ["tasks", "restore"] for entry in alias_steps)
            and any(
                entry["args"][:2] == ["tasks", "view"] and "--plain" in entry["args"]
                for entry in alias_steps
            )
            and any(
                entry["args"][:2] == ["tasks", "view"] and "--json" in entry["args"]
                for entry in alias_steps
            ),
        },
        {
            "id": "no-unaccepted-discrepancies-declared",
            "ok": limitations_well_formed
            and surface_ids == expected_ids
            and inventory_matches_surfaces
            and all(node.get("status") in observed_statuses for node in nodes),
        },
    ]
    return {
        "id": "inventory_par05",
        "checks": checks,
        "nodes": records,
        "accepted_discrepancies": LIMITATIONS,
    }


def scenario_results(lock_path: Path, candidate_bin: str, oracle_bin: str | None) -> list[dict[str, Any]]:
    scenarios = sorted(SCENARIO_DIR.glob("hdb9-*.json"))
    if not scenarios:
        raise SystemExit("no hdb9 scenarios found")
    results: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory(prefix="hodei-hdb9-receipt-") as temporary:
        evidence_root = Path(temporary)
        for scenario_path in scenarios:
            scenario = json.loads(scenario_path.read_text(encoding="utf-8"))
            receipt = run_compat.evaluate(
                lock_path,
                scenario_path,
                oracle_bin,
                evidence_root,
                False,
                candidate_bin,
            )
            results.append(
                {
                    "id": scenario["id"],
                    "path": scenario_path.relative_to(REPO_ROOT).as_posix(),
                    "fixture": scenario["fixture"],
                    "outcome": receipt["outcome"],
                    "differences": receipt["differences"],
                    "reason": receipt["reason"],
                    "step_channels": receipt.get("step_channels", {}),
                    "channels": scenario["channels"],
                    "normalizations": [
                        entry["name"] for entry in scenario["normalizations"]
                    ],
                    "steps": [step["name"] for step in scenario["steps"]],
                    "oracle_sha256": receipt["oracle"]["sha256"],
                    "candidate_sha256": receipt["candidate"]["sha256"]
                    if receipt.get("candidate")
                    else None,
                }
            )
    return results


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--oracle-bin", default=None)
    parser.add_argument("--lock", default=str(run_compat.DEFAULT_LOCK))
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    args = parser.parse_args()

    lock_path = Path(args.lock).resolve()
    lock = run_compat.load_toml(lock_path)
    oracle = run_compat.resolve_oracle(lock, args.oracle_bin)
    oracle_bin = oracle["path"]
    candidate_bin = str(Path(args.candidate_bin).resolve())

    scenarios = scenario_results(lock_path, candidate_bin, args.oracle_bin)
    with tempfile.TemporaryDirectory(prefix="hodei-hdb9-cases-") as temporary:
        root = Path(temporary)
        raw_cases = [
            worktree_case(candidate_bin, oracle_bin, root),
            partial_delete_case(candidate_bin, root),
            partial_demote_case(candidate_bin, root),
            inventory_case(),
        ]
    cases: list[dict[str, Any]] = []
    for case in raw_cases:
        failed = [check["id"] for check in case["checks"] if not check["ok"]]
        entry = {
            "id": case["id"],
            "outcome": "PASS" if not failed else "FAIL",
            "checks": case["checks"],
            "failed": failed,
        }
        for key, value in case.items():
            if key not in {"id", "checks"}:
                entry[key] = value
        cases.append(entry)
    passed_scenarios = [
        entry for entry in scenarios if entry["outcome"] == run_compat.STATE_PASS
    ]
    passed_cases = [entry for entry in cases if entry["outcome"] == "PASS"]
    all_ok = len(passed_scenarios) == len(scenarios) and len(passed_cases) == len(cases)
    receipt = {
        "schema": "hodei-boards/hdb9-receipt@1",
        "program": "PAR-05/HDB-9",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": git_state(),
        "lock": {
            "path": lock_path.relative_to(REPO_ROOT).as_posix(),
            "sha256": sha256_file(lock_path),
            "snapshot": {
                "commit": lock["snapshot"]["commit"],
                "source_digest": lock["snapshot"]["source_digest"],
                "package_version": lock["snapshot"]["package_version"],
            },
            "host": lock["host"],
        },
        "oracle": {
            "path": oracle["path"],
            "sha256": oracle["sha256"],
        },
        "candidate": {
            "path": candidate_bin,
            "sha256": sha256_file(Path(candidate_bin)),
            "version": candidate_version(candidate_bin),
            "runtime": "candidate built executable",
        },
        "summary": {
            "scenarios_total": len(scenarios),
            "scenarios_pass": len(passed_scenarios),
            "scenarios_non_pass": [
                entry["id"] for entry in scenarios if entry["outcome"] != run_compat.STATE_PASS
            ],
            "cases_total": len(cases),
            "cases_pass": len(passed_cases),
            "cases_non_pass": [
                entry["id"] for entry in cases if entry["outcome"] != "PASS"
            ],
            "all_pass": all_ok,
        },
        "outcome": "PASS" if all_ok else "FAIL",
        "limitations": LIMITATIONS,
        "scenarios": scenarios,
        "cases": cases,
    }
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(
        json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    print(json.dumps(receipt["summary"], indent=2, ensure_ascii=False))
    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main())
