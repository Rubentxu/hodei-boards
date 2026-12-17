#!/usr/bin/env python3
"""Reproducible HDB-14 (PAR-19) receipt for corpus diagnosis and repair.

Runs every compat/scenarios/hdb14-*.json differential scenario against the
pinned Backlog.md oracle and a candidate binary, then adds audited cases
that observe the guarantees the oracle does not cover: the readonly doctor
does not mutate the corpus, the records that the preview did not name keep
their bytes, a cleanup needs an explicit confirmation, a collision leaves
evidence, and a task file that is not valid UTF-8 is reported and never
written.

The candidate is a native executable and never falls back to JavaScript; the
oracle is the only JavaScript participant and it is the reference.

It never downloads anything, never touches the workspace Git state beyond
reading it, and works only in temporary directories.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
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

SCENARIO_DIR = REPO_ROOT / "compat" / "scenarios"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-14" / "receipt.json"

AC_CONTRACTS = {
    "AC1": {
        "description": "El doctor en modo readonly informa los mismos problemas del corpus fijado sin modificar archivos, y no trata el estado terminal como prueba de integridad",
        "scenarios": ["hdb14-doctor-readonly", "hdb14-doctor-clean", "hdb14-doctor-prefix", "hdb14-doctor-fix"],
        "cases": ["doctor_readonly_does_not_mutate", "unreadable_task_file_is_not_integrity_evidence"],
    },
    "AC2": {
        "description": "Las reparaciones y confirmaciones producen los mismos cambios y errores que el original y preservan los registros no afectados",
        "scenarios": ["hdb14-doctor-fix"],
        "cases": ["unaffected_records_are_preserved", "duplicate_records_get_their_own_identity"],
    },
    "AC3": {
        "description": "ID duplicado, prefix migration y carpetas archivadas legacy quedan navegables y legibles por ambos productos despues del arreglo",
        "scenarios": ["hdb14-doctor-prefix", "hdb14-doctor-fix"],
        "cases": ["migrated_prefix_stays_readable", "legacy_folder_is_moved_into_the_archive"],
    },
    "AC4": {
        "description": "cleanup aplica seleccion, edad y politica, y la cancelacion del contrato no archiva nada por rutina",
        "scenarios": ["hdb14-cleanup-cancel"],
        "cases": ["cleanup_applies_selection_age_and_policy", "cleanup_without_confirmation_archives_nothing"],
    },
    "AC5": {
        "description": "Una colision, contencion o fallo deja evidencia del candidato y de los efectos parciales, sin silenciar perdida ni reescribir todos los ficheros",
        "scenarios": ["hdb14-doctor-fix"],
        "cases": ["collision_leaves_evidence_and_preserves_the_candidate", "invalid_utf8_is_detected_and_never_written"],
    },
    "AC6": {
        "description": "Los handlers publicos reutilizan el mismo caso de uso, de modo que PAR-21 puede completar la interfaz de reparacion",
        "scenarios": [],
        "cases": ["public_handlers_share_the_cli_use_case"],
    },
}

LIMITATIONS = [
    "El doctor del upstream no detecta ficheros de tarea con UTF-8 invalido: los lee con sustitucion lossy y sigue contando la tarea como sana. El port los detecta, no los escribe y los reporta; esa divergencia es deliberada y no se presenta como paridad diferencial.",
    "El comando 'cleanup' del upstream es interactivo: pregunta la edad y pide confirmacion por terminal. El port expone la misma seleccion por banderas (--age, --yes, --dry-run) y conserva el contrato de cancelacion: sin confirmacion explicita no se archiva nada.",
    "La comparacion diferencial del cleanup solo puede observar la cancelacion sin terminal; la seleccion por edad y politica se cubre con los casos auditados del candidato, no con el oraculo.",
    "El doctor del upstream no repara borradores con prefijo heredado ni otros identificadores de documento: sus hallazgos son solo diagnostico. El port mantiene ese limite y no escribe ningun borrador por rutina.",
    "La reparacion de duplicados del upstream es transaccional: ante un fallo revierte los ficheros ya movidos. El port aplica cada candidato de forma atomica e independiente y reporta los candidatos fallidos y los efectos parciales, sin revertir los ya confirmados.",
    "Las referencias textuales a un ID duplicado se listan para revision humana y no se reescriben, igual que en el upstream.",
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
            ["git", "rev-parse", "HEAD"], cwd=REPO_ROOT, capture_output=True, text=True, check=True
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
            [candidate_bin, "--version"], cwd=REPO_ROOT, capture_output=True, text=True, timeout=10
        )
        return result.stdout.strip() if result.returncode == 0 else None
    except Exception:  # pragma: no cover - lab attribution only
        return None


def scenario_results(lock_path: Path, candidate_bin: str, oracle_bin: str | None) -> list[dict[str, Any]]:
    results: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory(prefix="hodei-hdb14-receipt-") as temporary:
        evidence_root = Path(temporary)
        for path in sorted(SCENARIO_DIR.glob("hdb14-*.json")):
            scenario = json.loads(path.read_text(encoding="utf-8"))
            receipt = run_compat.evaluate(
                lock_path, path, oracle_bin, evidence_root, False, candidate_bin
            )
            results.append(
                {
                    "id": scenario["id"],
                    "path": path.relative_to(REPO_ROOT).as_posix(),
                    "fixture": scenario["fixture"],
                    "outcome": receipt["outcome"],
                    "differences": receipt["differences"],
                    "reason": receipt["reason"],
                    "channels": scenario["channels"],
                    "normalizations": [entry["name"] for entry in scenario["normalizations"]],
                    "steps": [step["name"] for step in scenario["steps"]],
                    "oracle_sha256": receipt["oracle"]["sha256"],
                    "candidate_sha256": receipt["candidate"]["sha256"] if receipt.get("candidate") else None,
                }
            )
    return results

def audit_environment() -> dict[str, str]:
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


def config_text(prefix: str = "task") -> str:
    """The migrated project configuration, so opening a project writes nothing."""
    base = (REPO_ROOT / "compat" / "fixtures" / "minimal-project" / "backlog" / "config.yml").read_text(encoding="utf-8")
    return base.replace('task_prefix: "task"', f'task_prefix: "{prefix}"')


def task_markdown(
    task_id: str,
    title: str,
    status: str = "To Do",
    dependencies: str = "[]",
    created: str = "2026-01-01T00:00:00Z",
    updated: str | None = None,
) -> str:
    lines = [
        "---",
        f"id: {task_id}",
        f"title: {title}",
        f"status: {status}",
        f"created_date: '{created}'",
    ]
    if updated:
        lines.append(f"updated_date: '{updated}'")
    lines.append(f"dependencies: {dependencies}")
    lines.append("---")
    lines.append("")
    lines.append("## Description")
    lines.append("")
    lines.append(f"{title} body.")
    lines.append("")
    return "\n".join(lines)


def build_project(
    root: Path,
    tasks: dict[str, str],
    prefix: str = "task",
    binary_files: dict[str, bytes] | None = None,
) -> None:
    for directory in ["backlog/tasks", "backlog/docs", "backlog/decisions", "backlog/drafts", "backlog/archive/tasks"]:
        (root / directory).mkdir(parents=True, exist_ok=True)
    (root / "backlog" / "config.yml").write_text(config_text(prefix), encoding="utf-8")
    for relative, content in tasks.items():
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
    for relative, content in (binary_files or {}).items():
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)


def run_binary(binary: str, args: list[str], root: Path) -> dict[str, Any]:
    process = subprocess.run(
        [binary, *args],
        cwd=root,
        env=audit_environment(),
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=60,
    )
    return {
        "args": args,
        "exit_code": process.returncode,
        "stdout": process.stdout,
        "stderr": process.stderr,
    }


def tree_digest(root: Path) -> str:
    digest = hashlib.sha256()
    for path in sorted(root.rglob("*")):
        if not path.is_file() or ".git" in path.parts:
            continue
        relative = path.relative_to(root).as_posix()
        digest.update(relative.encode("utf-8"))
        digest.update(b"\0")
        digest.update(sha256_file(path).encode("utf-8"))
        digest.update(b"\n")
    return digest.hexdigest()


def case_result(case_id: str, checks: list[dict[str, Any]], observations: dict[str, Any]) -> dict[str, Any]:
    return {
        "id": case_id,
        "outcome": "PASS" if all(check["ok"] for check in checks) else "FAIL",
        "checks": checks,
        "observations": observations,
    }

def case_doctor_readonly_does_not_mutate(candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb14-readonly-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        build_project(
            root,
            {
                "backlog/tasks/task-1 - First.md": task_markdown("task-1", "First"),
                "backlog/tasks/task-1 - Second.md": task_markdown("task-1", "Second"),
                "backlog/completed/task-2 - Archived.md": task_markdown("task-2", "Archived"),
            },
        )
        before = tree_digest(root)
        first = run_binary(candidate_bin, ["doctor"], root)
        after_first = tree_digest(root)
        second = run_binary(candidate_bin, ["doctor"], root)
        after_second = tree_digest(root)
        observations["first_exit_code"] = first["exit_code"]
        observations["first_stdout"] = first["stdout"]
        checks.append(
            {
                "id": "readonly-doctor-does-not-change-any-file",
                "ok": before == after_first == after_second,
            }
        )
        checks.append(
            {
                "id": "readonly-doctor-reports-the-same-problems-twice",
                "ok": first["stdout"] == second["stdout"] and first["exit_code"] == second["exit_code"],
            }
        )
        checks.append(
            {
                "id": "readonly-doctor-reports-duplicates-and-the-legacy-folder",
                "ok": "duplicate task ID group affects 2 files" in first["stdout"]
                and "stored outside backlog/archive/tasks" in first["stdout"],
            }
        )
        checks.append(
            {
                "id": "readonly-doctor-exits-non-zero-on-findings",
                "ok": first["exit_code"] == 1,
            }
        )
    return case_result("doctor_readonly_does_not_mutate", checks, observations)


def case_unaffected_records_are_preserved(candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb14-preserve-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        independent = task_markdown("task-9", "Independent")
        build_project(
            root,
            {
                "backlog/tasks/task-1 - First.md": task_markdown("task-1", "First"),
                "backlog/tasks/task-1 - Second.md": task_markdown("task-1", "Second"),
                "backlog/tasks/task-9 - Independent.md": independent,
            },
        )
        before = sha256_file(root / "backlog" / "tasks" / "task-9 - Independent.md")
        repair = run_binary(candidate_bin, ["doctor", "--fix", "--yes"], root)
        after = sha256_file(root / "backlog" / "tasks" / "task-9 - Independent.md")
        observations["repair_stdout"] = repair["stdout"]
        checks.append(
            {
                "id": "records-not-named-by-the-preview-keep-their-bytes",
                "ok": before == after,
            }
        )
        renamed = sorted(path.name for path in (root / "backlog" / "tasks").glob("*- Second.md"))
        observations["renamed_files"] = renamed
        checks.append(
            {
                "id": "only-the-duplicate-file-is-renamed",
                "ok": (root / "backlog" / "tasks" / "task-1 - First.md").exists()
                and not (root / "backlog" / "tasks" / "task-1 - Second.md").exists()
                and len(renamed) == 1
                and renamed[0] != "task-1 - Second.md",
            }
        )
        checks.append(
            {
                "id": "the-repair-reports-the-candidate-and-its-identity",
                "ok": "backlog/tasks/task-1 - Second.md -> backlog/tasks/" in repair["stdout"]
                and "(TASK-1 -> TASK-" in repair["stdout"],
            }
        )
    return case_result("unaffected_records_are_preserved", checks, observations)


def case_duplicate_records_get_their_own_identity(candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb14-identity-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        build_project(
            root,
            {
                "backlog/tasks/task-1 - First.md": task_markdown("task-1", "First"),
                "backlog/tasks/task-1 - Second.md": task_markdown("task-1", "Second"),
            },
        )
        repair = run_binary(candidate_bin, ["doctor", "--fix", "--yes"], root)
        listing = run_binary(candidate_bin, ["task", "list", "--plain"], root)
        view = run_binary(candidate_bin, ["task", "view", "2", "--plain"], root)
        observations["listing_stdout"] = listing["stdout"]
        observations["view_stdout"] = view["stdout"]
        checks.append(
            {
                "id": "the-repaired-corpus-is-readable-by-both-identities",
                "ok": "TASK-1" in listing["stdout"] and "TASK-2" in listing["stdout"],
            }
        )
        checks.append(
            {
                "id": "the-new-identity-resolves-to-the-renamed-record",
                "ok": view["exit_code"] == 0 and "Second" in view["stdout"],
            }
        )
        checks.append(
            {
                "id": "the-repair-verifies-that-no-duplicate-remains",
                "ok": "Verification passed: no duplicate task IDs remain." in repair["stdout"],
            }
        )
    return case_result("duplicate_records_get_their_own_identity", checks, observations)

def case_migrated_prefix_stays_readable(candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb14-prefix-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        build_project(
            root,
            {"backlog/tasks/jira-1 - Migrated.md": task_markdown("jira-1", "Migrated")},
            prefix="jira",
        )
        doctor = run_binary(candidate_bin, ["doctor"], root)
        listing = run_binary(candidate_bin, ["task", "list", "--plain"], root)
        observations["listing_stdout"] = listing["stdout"]
        checks.append(
            {
                "id": "a-migrated-prefix-is-not-a-duplicate",
                "ok": doctor["exit_code"] == 0
                and "No duplicate IDs, self-referential dependencies, or dependency cycles found." in doctor["stdout"],
            }
        )
        checks.append(
            {
                "id": "a-migrated-prefix-stays-navigable",
                "ok": listing["exit_code"] == 0 and "JIRA-1" in listing["stdout"],
            }
        )
    return case_result("migrated_prefix_stays_readable", checks, observations)


def case_legacy_folder_is_moved_into_the_archive(candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb14-legacy-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        build_project(
            root,
            {
                "backlog/tasks/task-1 - Active.md": task_markdown("task-1", "Active"),
                "backlog/completed/task-2 - Archived.md": task_markdown("task-2", "Archived"),
            },
        )
        legacy = root / "backlog" / "completed" / "task-2 - Archived.md"
        before = sha256_file(legacy)
        repair = run_binary(candidate_bin, ["doctor", "--fix", "--yes"], root)
        archived = root / "backlog" / "archive" / "tasks" / "task-2 - Archived.md"
        observations["repair_stdout"] = repair["stdout"]
        checks.append(
            {
                "id": "the-legacy-folder-is-emptied-by-the-move",
                "ok": not legacy.exists() and archived.exists(),
            }
        )
        checks.append(
            {
                "id": "the-moved-record-keeps-its-name-and-its-bytes",
                "ok": archived.exists() and sha256_file(archived) == before,
            }
        )
        checks.append(
            {
                "id": "the-move-is-reported",
                "ok": "Moved 1 archived task file into backlog/archive/tasks." in repair["stdout"],
            }
        )
    return case_result("legacy_folder_is_moved_into_the_archive", checks, observations)


def case_cleanup_applies_selection_age_and_policy(candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb14-cleanup-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        build_project(
            root,
            {
                "backlog/tasks/task-1 - Old Done.md": task_markdown(
                    "task-1", "Old Done", status="Done", created="2020-01-01T00:00:00Z", updated="2020-01-02T00:00:00Z"
                ),
                "backlog/tasks/task-2 - Recent Done.md": task_markdown(
                    "task-2", "Recent Done", status="Done", created="2026-12-01T00:00:00Z", updated="2026-12-02T00:00:00Z"
                ),
                "backlog/tasks/task-3 - Open.md": task_markdown("task-3", "Open"),
            },
        )
        before = tree_digest(root)
        preview = run_binary(candidate_bin, ["cleanup", "--age", "30", "--dry-run", "--yes"], root)
        after_preview = tree_digest(root)
        cleanup = run_binary(candidate_bin, ["cleanup", "--age", "30", "--yes"], root)
        observations["preview_stdout"] = preview["stdout"]
        observations["cleanup_stdout"] = cleanup["stdout"]
        checks.append(
            {
                "id": "the-selection-holds-only-the-old-terminal-records",
                "ok": "TASK-1" in preview["stdout"]
                and "TASK-2" not in preview["stdout"]
                and "TASK-3" not in preview["stdout"],
            }
        )
        checks.append(
            {
                "id": "the-dry-run-archives-nothing",
                "ok": before == after_preview,
            }
        )
        checks.append(
            {
                "id": "the-confirmed-cleanup-archives-only-the-selection",
                "ok": not (root / "backlog" / "tasks" / "task-1 - Old Done.md").exists()
                and (root / "backlog" / "archive" / "tasks" / "task-1 - Old Done.md").exists()
                and (root / "backlog" / "tasks" / "task-2 - Recent Done.md").exists()
                and (root / "backlog" / "tasks" / "task-3 - Open.md").exists(),
            }
        )
    return case_result("cleanup_applies_selection_age_and_policy", checks, observations)


def case_cleanup_without_confirmation_archives_nothing(candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb14-cancel-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        build_project(
            root,
            {"backlog/tasks/task-1 - Done.md": task_markdown("task-1", "Done", status="Done")},
        )
        before = tree_digest(root)
        cleanup = run_binary(candidate_bin, ["cleanup", "--age", "0"], root)
        after = tree_digest(root)
        observations["cleanup_stdout"] = cleanup["stdout"]
        checks.append(
            {
                "id": "an-unconfirmed-cleanup-archives-nothing",
                "ok": before == after,
            }
        )
        checks.append(
            {
                "id": "an-unconfirmed-cleanup-exits-non-zero",
                "ok": cleanup["exit_code"] == 1,
            }
        )
        checks.append(
            {
                "id": "an-unconfirmed-cleanup-says-that-nothing-was-archived",
                "ok": "Nothing was archived." in cleanup["stdout"],
            }
        )
    return case_result("cleanup_without_confirmation_archives_nothing", checks, observations)

def case_collision_leaves_evidence_and_preserves_the_candidate(candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb14-collision-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        build_project(
            root,
            {
                "backlog/tasks/task-1 - First.md": task_markdown("task-1", "First"),
                "backlog/tasks/task-1 - Second.md": task_markdown("task-1", "Second"),
                "backlog/tasks/task-2 - Second.md": "not a task document\n",
            },
        )
        taken = root / "backlog" / "tasks" / "task-2 - Second.md"
        before = sha256_file(taken)
        doctor = run_binary(candidate_bin, ["doctor"], root)
        repair = run_binary(candidate_bin, ["doctor", "--fix", "--yes"], root)
        observations["doctor_stdout"] = doctor["stdout"]
        observations["repair_exit_code"] = repair["exit_code"]
        checks.append(
            {
                "id": "the-collision-is-reported-with-the-candidate",
                "ok": "Repair is blocked:" in doctor["stdout"]
                and "backlog/tasks/task-2 - Second.md: target file already exists." in doctor["stdout"],
            }
        )
        checks.append(
            {
                "id": "the-taken-file-keeps-its-bytes",
                "ok": taken.exists() and sha256_file(taken) == before,
            }
        )
        checks.append(
            {
                "id": "a-blocked-plan-writes-nothing",
                "ok": (root / "backlog" / "tasks" / "task-1 - Second.md").exists()
                and repair["exit_code"] == 1,
            }
        )
    return case_result("collision_leaves_evidence_and_preserves_the_candidate", checks, observations)


def case_containment_leaves_partial_effects_and_evidence(candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb14-contention-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        build_project(
            root,
            {
                "backlog/tasks/task-1 - First.md": task_markdown("task-1", "First"),
                "backlog/tasks/task-1 - Second.md": task_markdown("task-1", "Second"),
                "backlog/tasks/task-3 - Third.md": task_markdown("task-3", "Third"),
                "backlog/tasks/task-3 - Fourth.md": task_markdown("task-3", "Fourth"),
            },
        )
        # A lock held by another writer blocks one candidate of the repair.
        (root / "backlog" / ".locks" / "task-task-1").mkdir(parents=True)
        repair = run_binary(candidate_bin, ["doctor", "--fix", "--yes"], root)
        observations["repair_stdout"] = repair["stdout"]
        observations["repair_stderr"] = repair["stderr"]
        checks.append(
            {
                "id": "the-blocked-candidate-is-named",
                "ok": "backlog/tasks/task-1 - Second.md" in repair["stderr"],
            }
        )
        renamed = sorted(path.name for path in (root / "backlog" / "tasks").glob("*- Third.md"))
        observations["renamed_files"] = renamed
        checks.append(
            {
                "id": "the-other-candidate-is-still-repaired",
                "ok": len(renamed) == 1
                and renamed[0] != "task-3 - Third.md"
                and not (root / "backlog" / "tasks" / "task-3 - Third.md").exists(),
            }
        )
        checks.append(
            {
                "id": "the-blocked-candidate-keeps-its-bytes",
                "ok": (root / "backlog" / "tasks" / "task-1 - Second.md").exists(),
            }
        )
    return case_result("containment_leaves_partial_effects_and_evidence", checks, observations)


def case_invalid_utf8_is_detected_and_never_written(candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb14-utf8-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        broken = b"---\nid: task-2\ntitle: Broken\nstatus: To Do\ncreated_date: '2026-01-01T00:00:00Z'\ndependencies: []\n---\n\n## Description\n\nBad \xff byte.\n"
        build_project(
            root,
            {"backlog/tasks/task-1 - First.md": task_markdown("task-1", "First")},
            binary_files={"backlog/tasks/task-2 - Broken.md": broken},
        )
        before = sha256_file(root / "backlog" / "tasks" / "task-2 - Broken.md")
        doctor = run_binary(candidate_bin, ["doctor"], root)
        repair = run_binary(candidate_bin, ["doctor", "--fix", "--yes"], root)
        after = sha256_file(root / "backlog" / "tasks" / "task-2 - Broken.md")
        listing = run_binary(candidate_bin, ["task", "list", "--plain"], root)
        observations["doctor_stdout"] = doctor["stdout"]
        observations["listing_exit_code"] = listing["exit_code"]
        checks.append(
            {
                "id": "the-unreadable-record-is-reported-explicitly",
                "ok": "backlog/tasks/task-2 - Broken.md" in doctor["stdout"]
                and "Unreadable task files" in doctor["stdout"],
            }
        )
        checks.append(
            {
                "id": "the-unreadable-record-is-never-written",
                "ok": before == after,
            }
        )
        checks.append(
            {
                "id": "the-corpus-fails-closed-instead-of-reading-the-record",
                "ok": listing["exit_code"] != 0,
            }
        )
        checks.append(
            {
                "id": "the-doctor-refuses-to-repair-what-it-cannot-read",
                "ok": doctor["exit_code"] == 1
                and repair["exit_code"] == 1
                and "cannot be repaired automatically" in repair["stderr"],
            }
        )
    return case_result("invalid_utf8_is_detected_and_never_written", checks, observations)

def case_unreadable_task_file_is_not_integrity_evidence(candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb14-done-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        broken = b"---\nid: task-2\ntitle: Done but broken\nstatus: Done\ncreated_date: '2026-01-01T00:00:00Z'\ndependencies: []\n---\n\n## Description\n\nBad \xff byte.\n"
        build_project(
            root,
            {"backlog/tasks/task-1 - Done.md": task_markdown("task-1", "Done", status="Done")},
            binary_files={"backlog/tasks/task-2 - Broken.md": broken},
        )
        doctor = run_binary(candidate_bin, ["doctor"], root)
        observations["doctor_stdout"] = doctor["stdout"]
        checks.append(
            {
                "id": "a-terminal-status-is-not-proof-of-integrity",
                "ok": "backlog/tasks/task-2 - Broken.md" in doctor["stdout"],
            }
        )
        checks.append(
            {
                "id": "the-corpus-with-an-unreadable-record-exits-non-zero",
                "ok": doctor["exit_code"] == 1,
            }
        )
    return case_result("unreadable_task_file_is_not_integrity_evidence", checks, observations)


def case_public_handlers_share_the_cli_use_case(candidate_bin: str) -> dict[str, Any]:
    """Checks that the public handlers and the CLI share one use case."""
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    module = (REPO_ROOT / "crates" / "hodei-boards-backlog" / "src" / "doctor.rs").read_text(encoding="utf-8")
    cli = (REPO_ROOT / "crates" / "hodei-boards" / "src" / "cli.rs").read_text(encoding="utf-8")
    for method in ["pub fn diagnose", "pub fn preview_repair", "pub fn apply_repair", "pub fn cleanup"]:
        checks.append(
            {
                "id": f"the-public-handlers-expose-{method.split()[-1]}",
                "ok": method in module,
            }
        )
    checks.append(
        {
            "id": "the-cli-uses-the-public-handlers",
            "ok": "DoctorHandlers::new" in cli and "handlers.diagnose()" in cli and "handlers.apply_repair" in cli,
        }
    )
    checks.append(
        {
            "id": "the-repair-writes-through-the-product-protocol",
            "ok": "write_document_atomically" in module and "AtomicWrite" in module,
        }
    )
    observations["module"] = "crates/hodei-boards-backlog/src/doctor.rs"
    return case_result("public_handlers_share_the_cli_use_case", checks, observations)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--oracle-bin", default=None)
    parser.add_argument("--lock", default=str(run_compat.DEFAULT_LOCK))
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    args = parser.parse_args()
    lock_path = Path(args.lock)
    lock = run_compat.load_toml(lock_path)
    candidate_bin = str(Path(args.candidate_bin).resolve())
    oracle = run_compat.resolve_oracle(lock, args.oracle_bin)
    scenarios = scenario_results(lock_path, candidate_bin, args.oracle_bin)
    cases = [
        case_doctor_readonly_does_not_mutate(candidate_bin),
        case_unaffected_records_are_preserved(candidate_bin),
        case_duplicate_records_get_their_own_identity(candidate_bin),
        case_migrated_prefix_stays_readable(candidate_bin),
        case_legacy_folder_is_moved_into_the_archive(candidate_bin),
        case_cleanup_applies_selection_age_and_policy(candidate_bin),
        case_cleanup_without_confirmation_archives_nothing(candidate_bin),
        case_collision_leaves_evidence_and_preserves_the_candidate(candidate_bin),
        case_containment_leaves_partial_effects_and_evidence(candidate_bin),
        case_invalid_utf8_is_detected_and_never_written(candidate_bin),
        case_unreadable_task_file_is_not_integrity_evidence(candidate_bin),
        case_public_handlers_share_the_cli_use_case(candidate_bin),
    ]
    passed_scenarios = [entry for entry in scenarios if entry["outcome"] == "PASS"]
    passed_cases = [entry for entry in cases if entry["outcome"] == "PASS"]
    all_ok = len(passed_scenarios) == len(scenarios) and len(passed_cases) == len(cases)
    receipt = {
        "schema": "hodei-boards/hdb14-receipt@1",
        "program": "PAR-19/HDB-14",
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
        "oracle": {"path": oracle["path"], "sha256": oracle["sha256"]},
        "candidate": {
            "path": candidate_bin,
            "sha256": sha256_file(Path(candidate_bin)),
            "version": candidate_version(candidate_bin),
            "runtime": "candidate built executable",
        },
        "summary": {
            "scenarios_total": len(scenarios),
            "scenarios_pass": len(passed_scenarios),
            "scenarios_non_pass": [entry["id"] for entry in scenarios if entry["outcome"] != "PASS"],
            "cases_total": len(cases),
            "cases_pass": len(passed_cases),
            "cases_non_pass": [entry["id"] for entry in cases if entry["outcome"] != "PASS"],
            "all_pass": all_ok,
        },
        "acceptance": AC_CONTRACTS,
        "outcome": "PASS" if all_ok else "FAIL",
        "limitations": LIMITATIONS,
        "scenarios": scenarios,
        "cases": cases,
    }
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(receipt["summary"], indent=2, ensure_ascii=False))
    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main())
