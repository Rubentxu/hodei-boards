#!/usr/bin/env python3
"""Reproducible HDB-12 (PAR-07) receipt for Git writes and callbacks.

Runs every compat/scenarios/hdb12-*.json differential scenario against the
pinned Backlog.md oracle and a candidate binary, then adds audited cases on
fresh temporary Git repositories (RA2-01/RA2-02) and a contract matrix tying
AC1-AC8 and COMP-010/011/034/036/046 to executable evidence.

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
BEHAVIORS = REPO_ROOT / "compat" / "parity" / "behaviors.json"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-12" / "receipt.json"
AUDIT_DIR = Path(os.environ.get("HDB12_AUDIT_DIR", tempfile.gettempdir())) / "hodei-hdb12-audit"

BEHAVIOR_SCENARIOS = {
    "COMP-011": ["hdb12-worktree-ids"],
    "COMP-034": ["hdb12-autocommit-scope", "hdb12-hooks", "hdb12-hooks-bypass"],
    "COMP-036": ["hdb12-commit-failure"],
    "COMP-046": ["hdb12-callbacks"],
}

AC_CONTRACTS = {
    "AC1": {
        "description": "El auto-commit solo actua con auto_commit activo, filesystem_only desactivado y repositorio Git; respeta el gate de configuracion",
        "scenarios": ["hdb12-autocommit-scope"],
        "cases": ["ra2_01_autocommit_scope_and_failure_effects"],
    },
    "AC2": {
        "description": "Cada operacion (tarea, draft, documento, decision y renombrado/movimiento) commitea solo sus rutas con el mensaje y staging del oraculo",
        "scenarios": ["hdb12-autocommit-scope"],
        "cases": ["ra2_01_autocommit_scope_and_failure_effects"],
    },
    "AC3": {
        "description": "Fallo de commit devuelve recibo con el cambio ya aplicado, conserva los efectos en disco y revierte la creacion de tarea",
        "scenarios": ["hdb12-commit-failure"],
        "cases": ["ra2_01_autocommit_scope_and_failure_effects"],
    },
    "AC4": {
        "description": "Worktrees comparten el espacio de IDs de tarea y los IDs archivados siguen reservados; create lock compartido en el git common dir",
        "scenarios": ["hdb12-worktree-ids"],
        "cases": ["ra2_02_worktree_ids_and_callbacks"],
    },
    "AC5": {
        "description": "Hooks pre-commit/prepare-commit-msg/commit-msg/post-commit se ejecutan y bypass_git_hooks solo omite pre-commit y commit-msg",
        "scenarios": ["hdb12-hooks", "hdb12-hooks-bypass"],
        "cases": [],
    },
    "AC6": {
        "description": "Callback onStatusChange usa entorno TASK_ID/OLD_STATUS/NEW_STATUS/TASK_TITLE, prioriza override por tarea, no bloquea si falla y Hosted es fail-closed",
        "scenarios": ["hdb12-callbacks"],
        "cases": ["ra2_02_worktree_ids_and_callbacks"],
    },
    "AC7": {
        "description": "Indice y working tree ajenos (staged/untracked) quedan intactos tras create/edit/move/archive con auto-commit",
        "scenarios": ["hdb12-autocommit-scope"],
        "cases": ["ra2_01_autocommit_scope_and_failure_effects"],
    },
    "AC8": {
        "description": "Evidencia diferencial reproducible contra el oraculo fijado, tests Rust y recibo sin declarar PASS sobre casos no ejecutados",
        "scenarios": [
            "hdb12-autocommit-scope",
            "hdb12-commit-failure",
            "hdb12-callbacks",
            "hdb12-hooks",
            "hdb12-hooks-bypass",
            "hdb12-worktree-ids",
        ],
        "cases": [
            "ra2_01_autocommit_scope_and_failure_effects",
            "ra2_02_worktree_ids_and_callbacks",
        ],
    },
}

LIMITATIONS = [
    "El perfil Hosted de callbacks se verifica en tests Rust (fail-closed sin spawn de sh -c); la CLI diferencial usa el perfil local compatible, igual que el oraculo en ejecucion local.",
    "No se valida integracion con rust-anything ni captura de pantalla de otra herramienta: RA2-01/RA2-02 son casos auditados reproducibles ejecutados directamente contra el binario candidato en repos Git efimeros, con aserciones explicitas en el recibo.",
    "Worktrees: se prueba asignacion compartida en worktrees locales anidados y reserva de IDs archivados; la lectura entre ramas/remotos y la ausencia global de conflictos pertenecen a PAR-08/HDB-13.",
    "Los hashes de commit y objetos Git difieren por fechas; la observacion Git normaliza commits por subject/name-status y el indice por digest de contenido normalizado, no por blob SHA crudo.",
    "Los escenarios no cubren fallos de hook que abortan el commit ni carreras entre procesos reales con reintentos; el pipeline replica el CAS y los reintentos del oraculo pero la evidencia se limita a los casos declarados.",
    "Los textos de --help y superficies HTTP/MCP/TUI quedan fuera de PAR-07; el corte cubre la CLI local y la capa Git de escritura.",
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


def load_scenarios() -> list[dict[str, Any]]:
    scenarios = sorted(SCENARIO_DIR.glob("hdb12-*.json"))
    if not scenarios:
        raise SystemExit("no hdb12 scenarios found")
    return [
        {**json.loads(path.read_text(encoding="utf-8")), "_path": path.relative_to(REPO_ROOT).as_posix()}
        for path in scenarios
    ]


def scenario_results(lock_path: Path, candidate_bin: str, oracle_bin: str | None) -> list[dict[str, Any]]:
    results: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory(prefix="hodei-hdb12-receipt-") as temporary:
        evidence_root = Path(temporary)
        for path in sorted(SCENARIO_DIR.glob("hdb12-*.json")):
            scenario = json.loads(path.read_text(encoding="utf-8"))
            receipt = run_compat.evaluate(lock_path, path, oracle_bin, evidence_root, False, candidate_bin)
            results.append(
                {
                    "id": scenario["id"],
                    "path": path.relative_to(REPO_ROOT).as_posix(),
                    "fixture": scenario["fixture"],
                    "outcome": receipt["outcome"],
                    "differences": receipt["differences"],
                    "reason": receipt["reason"],
                    "step_channels": receipt.get("step_channels", {}),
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


def git(repo: Path, args: list[str], env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null", *args],
        cwd=repo,
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )


def config_text(
    *, auto_commit: bool, filesystem_only: bool, extra: str = "", bypass_hooks: bool = False
) -> str:
    return (
        "project_name: \"HDB12 Audit\"\ndefault_status: \"To Do\"\n"
        "statuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\n"
        "date_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/msedit'\n"
        "auto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\n"
        "remote_operations: false\n"
        f"auto_commit: {str(auto_commit).lower()}\n"
        f"filesystem_only: {str(filesystem_only).lower()}\n"
        f"bypass_git_hooks: {str(bypass_hooks).lower()}\n"
        "check_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n"
        f"{extra}"
    )


def task_markdown(task_id: str, title: str, extra: str = "") -> str:
    return (
        f"---\nid: {task_id}\ntitle: {title}\nstatus: To Do\nassignee: []\n"
        "created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n"
        f"{extra}---\n\n## Description\n\n{title}.\n"
    )


def prepare_repo(root: Path, config: str, tasks: dict[str, str], env: dict[str, str]) -> None:
    for relative in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
        "backlog/docs",
        "backlog/archive/docs",
        "backlog/decisions",
        "backlog/archive/decisions",
    ]:
        (root / relative).mkdir(parents=True, exist_ok=True)
    (root / "backlog/config.yml").write_text(config, encoding="utf-8")
    for relative, content in tasks.items():
        target = root / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8")
    git(root, ["init", "-q", "-b", "main"], env)
    git(root, ["config", "user.name", "HDB12 Audit"], env)
    git(root, ["config", "user.email", "audit@example.invalid"], env)
    git(root, ["add", "-A"], env)
    git(root, ["commit", "-q", "--no-verify", "-m", "chore: baseline"], env)


def run_bin(candidate_bin: str, cwd: Path, args: list[str], env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [candidate_bin, *args], cwd=cwd, env=env, capture_output=True, text=True, timeout=30
    )


def ra2_01_case(candidate_bin: str) -> dict[str, Any]:
    env = audit_environment()
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb12-ra201-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        prepare_repo(root, config_text(auto_commit=True, filesystem_only=False), {}, env)
        (root / "PEER.txt").write_text("peer staged\n", encoding="utf-8")
        (root / "OTHER.txt").write_text("other untracked\n", encoding="utf-8")
        git(root, ["add", "PEER.txt"], env)

        created = run_bin(candidate_bin, root, ["task", "create", "Scoped Work"], env)
        subject = git(root, ["log", "-1", "--format=%s"], env).stdout.strip()
        committed = git(root, ["show", "--name-only", "--format=", "HEAD"], env).stdout.splitlines()
        status = git(root, ["status", "--porcelain"], env).stdout
        checks.append({"id": "auto-commit-scoped-create-message", "ok": created.returncode == 0 and subject == "Create task TASK-1"})
        checks.append(
            {
                "id": "auto-commit-only-task-path",
                "ok": any("backlog/tasks/task-1 - Scoped-Work.md" in line for line in committed)
                and not any("PEER.txt" in line or "OTHER.txt" in line for line in committed),
            }
        )
        checks.append(
            {
                "id": "peer-staged-and-untracked-preserved",
                "ok": "A  PEER.txt" in status and "?? OTHER.txt" in status,
            }
        )
        observations["create_subject"] = subject
        observations["create_paths"] = committed
        observations["status_after_create"] = status.splitlines()

        doc_created = run_bin(candidate_bin, root, ["doc", "create", "Spec A", "-t", "guide"], env)
        doc_updated = run_bin(candidate_bin, root, ["doc", "update", "doc-1", "--content", "# Body\n"], env)
        doc_subjects = git(root, ["log", "--reverse", "--format=%s"], env).stdout.splitlines()
        checks.append(
            {
                "id": "document-update-uses-add-document-message",
                "ok": doc_created.returncode == 0
                and doc_updated.returncode == 0
                and doc_subjects[-2:] == ["backlog: Add document doc-1", "backlog: Add document doc-1"],
            }
        )

        head_before = git(root, ["rev-parse", "HEAD"], env).stdout.strip()
        (root / ".git/index.lock").write_text("", encoding="utf-8")
        failed_archive = run_bin(candidate_bin, root, ["task", "archive", "1"], env)
        head_after = git(root, ["rev-parse", "HEAD"], env).stdout.strip()
        archive_err = failed_archive.stderr
        checks.append(
            {
                "id": "commit-failure-receipt-names-applied-change",
                "ok": failed_archive.returncode == 1
                and "Task TASK-1 was archived, but committing the change failed: Git command failed" in archive_err,
            }
        )
        checks.append(
            {
                "id": "commit-failure-keeps-effects-and-head",
                "ok": (root / "backlog/archive/tasks/task-1 - Scoped-Work.md").is_file()
                and head_before == head_after,
            }
        )
        failed_create = run_bin(candidate_bin, root, ["task", "create", "Never Created"], env)
        checks.append(
            {
                "id": "commit-failure-create-rolls-back",
                "ok": failed_create.returncode == 1
                and "Git operation 'commit task file " in failed_create.stderr
                and not (root / "backlog/tasks/task-2 - Never-Created.md").exists(),
            }
        )
        observations["archive_stderr"] = archive_err.splitlines()[:2]
        observations["create_stderr"] = failed_create.stderr.splitlines()[:1]
    failed = [check["id"] for check in checks if not check["ok"]]
    return {"id": "ra2_01_autocommit_scope_and_failure_effects", "outcome": "PASS" if not failed else "FAIL", "checks": checks, "failed": failed, "observations": observations}


def ra2_02_case(candidate_bin: str) -> dict[str, Any]:
    env = audit_environment()
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb12-ra202-") as temporary:
        base = Path(temporary)
        root = base / "work"
        root.mkdir()
        prepare_repo(
            root,
            config_text(auto_commit=True, filesystem_only=False),
            {"backlog/tasks/task-1 - Shared Base.md": task_markdown("TASK-1", "Shared Base")},
            env,
        )
        git(root, ["worktree", "add", "-q", "-b", "wt", "wt"], env)
        worktree = root / "wt"

        main_create = run_bin(candidate_bin, root, ["task", "create", "Main New"], env)
        wt_create = run_bin(candidate_bin, worktree, ["task", "create", "Worktree New"], env)
        archive_main = run_bin(candidate_bin, root, ["task", "archive", "2"], env)
        wt_after_archive = run_bin(candidate_bin, worktree, ["task", "create", "After Archive"], env)
        checks.append(
            {
                "id": "worktrees-share-task-id-namespace",
                "ok": main_create.returncode == 0
                and "Created task TASK-2" in main_create.stdout
                and wt_create.returncode == 0
                and "Created task TASK-3" in wt_create.stdout
                and (worktree / "backlog/tasks/task-3 - Worktree-New.md").is_file(),
            }
        )
        checks.append(
            {
                "id": "archived-task-number-stays-reserved-in-worktree",
                "ok": archive_main.returncode == 0
                and wt_after_archive.returncode == 0
                and "Created task TASK-4" in wt_after_archive.stdout,
            }
        )
        (root / "backlog/config.yml").write_text(
            config_text(auto_commit=True, filesystem_only=False).replace(
                'task_prefix: "task"', 'task_prefix: "ops"'
            ),
            encoding="utf-8",
        )
        prefixed = run_bin(candidate_bin, root, ["task", "create", "Prefixed"], env)
        checks.append(
            {
                "id": "configured-task-prefix-applied",
                "ok": prefixed.returncode == 0 and "Created task OPS-1" in prefixed.stdout,
            }
        )
        observations["worktree_create_stdout"] = wt_create.stdout.strip().splitlines()[:1]
        observations["worktree_after_archive_stdout"] = wt_after_archive.stdout.strip().splitlines()[:1]
        observations["prefixed_stdout"] = prefixed.stdout.strip().splitlines()[:1]

    with tempfile.TemporaryDirectory(prefix="hodei-hdb12-ra202-cb-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        prepare_repo(
            root,
            config_text(
                auto_commit=False,
                filesystem_only=True,
                extra="on_status_change: 'echo global:$TASK_ID:$OLD_STATUS:$NEW_STATUS:$TASK_TITLE >> callback.log'\n",
            ),
            {
                "backlog/tasks/task-1 - Override.md": task_markdown(
                    "TASK-1", "Override", "onStatusChange: 'echo task:$TASK_ID:$NEW_STATUS >> callback.log'\n"
                ),
                "backlog/tasks/task-2 - Global.md": task_markdown("TASK-2", "Global"),
                "backlog/tasks/task-3 - Fail.md": task_markdown(
                    "TASK-3", "Fail", "onStatusChange: 'exit 1'\n"
                ),
            },
            env,
        )
        override = run_bin(candidate_bin, root, ["task", "edit", "1", "--status", "In Progress"], env)
        global_run = run_bin(candidate_bin, root, ["task", "edit", "2", "--status", "Done"], env)
        failing = run_bin(candidate_bin, root, ["task", "edit", "3", "--status", "Done"], env)
        log = (root / "callback.log").read_text(encoding="utf-8").splitlines() if (root / "callback.log").exists() else []
        checks.append(
            {
                "id": "callback-per-task-override-and-global-environment",
                "ok": override.returncode == 0
                and global_run.returncode == 0
                and log == ["task:TASK-1:In Progress", "global:TASK-2:To Do:Done:Global"],
            }
        )
        checks.append(
            {
                "id": "callback-failure-does-not-block-and-reports-stderr",
                "ok": failing.returncode == 0
                and "Status change callback failed for TASK-3: Unknown error" in failing.stderr
                and "status: Done" in (root / "backlog/tasks/task-3 - Fail.md").read_text(encoding="utf-8"),
            }
        )
        observations["callback_log"] = log
        observations["failing_stderr"] = failing.stderr.strip().splitlines()[:1]
    failed = [check["id"] for check in checks if not check["ok"]]
    return {"id": "ra2_02_worktree_ids_and_callbacks", "outcome": "PASS" if not failed else "FAIL", "checks": checks, "failed": failed, "observations": observations}


def inventory_case(outcomes: dict[str, str]) -> dict[str, Any]:
    behaviors_doc = json.loads(BEHAVIORS.read_text(encoding="utf-8"))
    rows = {row["behavior_id"]: row for row in behaviors_doc.get("behaviors", [])}
    records = []
    for behavior_id, scenario_ids in BEHAVIOR_SCENARIOS.items():
        row = rows.get(behavior_id)
        records.append(
            {
                "behavior_id": behavior_id,
                "family": row.get("family") if row else None,
                "declared_owners": row.get("owners") if row else None,
                "declared_tasks": row.get("hdb_tasks") if row else None,
                "scenarios": scenario_ids,
                "scenario_outcomes": {sid: outcomes.get(sid) for sid in scenario_ids},
            }
        )
    checks = [
        {
            "id": "all-declared-par07-behaviors-present",
            "ok": set(rows) >= set(BEHAVIOR_SCENARIOS),
        },
        {
            "id": "linked-behaviors-owned-by-par07-hdb12",
            "ok": all(
                record["declared_owners"] is not None
                and "PAR-07" in record["declared_owners"]
                and "HDB-12" in (record["declared_tasks"] or [])
                for record in records
            ),
        },
        {
            "id": "all-linked-behaviors-covered-with-passing-scenarios",
            "ok": all(
                record["scenarios"]
                and all(outcome == run_compat.STATE_PASS for outcome in record["scenario_outcomes"].values())
                for record in records
            ),
        },
    ]
    return {"id": "inventory_par07", "checks": checks, "behaviors": records, "accepted_discrepancies": LIMITATIONS}


def contract_matrix_case(outcomes: dict[str, str], case_outcomes: dict[str, str]) -> dict[str, Any]:
    contracts = []
    for ac, contract in AC_CONTRACTS.items():
        contracts.append(
            {
                "id": ac,
                "description": contract["description"],
                "scenarios": contract["scenarios"],
                "scenario_outcomes": {sid: outcomes.get(sid) for sid in contract["scenarios"]},
                "cases": contract["cases"],
                "case_outcomes": {cid: case_outcomes.get(cid) for cid in contract["cases"]},
            }
        )
    scenarios = {scenario["id"]: scenario for scenario in load_scenarios()}
    step_args = {sid: [step["args"] for step in scenario["steps"]] for sid, scenario in scenarios.items()}

    def has_step(sid: str, prefix: list[str]) -> bool:
        return any(args[: len(prefix)] == prefix for args in step_args.get(sid, []))

    checks = [
        {
            "id": "every-ac-maps-to-passing-scenarios-and-cases",
            "ok": all(
                contract["scenarios"]
                and all(outcome == run_compat.STATE_PASS for outcome in contract["scenario_outcomes"].values())
                and all(outcome == "PASS" for outcome in contract["case_outcomes"].values())
                for contract in contracts
            ),
        },
        {
            "id": "commit-scenarios-exercise-commands",
            "ok": has_step("hdb12-autocommit-scope", ["task", "create"])
            and has_step("hdb12-autocommit-scope", ["task", "archive"])
            and has_step("hdb12-autocommit-scope", ["doc", "archive"])
            and has_step("hdb12-autocommit-scope", ["decision", "restore"])
            and has_step("hdb12-commit-failure", ["task", "archive"])
            and has_step("hdb12-callbacks", ["task", "edit"])
            and has_step("hdb12-hooks", ["task", "create"])
            and has_step("hdb12-worktree-ids", ["task", "create"]),
        },
        {
            "id": "accepted-discrepancies-declared",
            "ok": len(LIMITATIONS) > 0,
        },
    ]
    return {"id": "git_write_contract_matrix", "checks": checks, "contracts": contracts, "accepted_discrepancies": LIMITATIONS}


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
    candidate_bin = str(Path(args.candidate_bin).resolve())

    scenarios = scenario_results(lock_path, candidate_bin, args.oracle_bin)
    outcomes = {entry["id"]: entry["outcome"] for entry in scenarios}
    raw_cases = [
        ra2_01_case(candidate_bin),
        ra2_02_case(candidate_bin),
    ]
    case_outcomes = {case["id"]: case["outcome"] for case in raw_cases}
    raw_cases.extend(
        [
            inventory_case(outcomes),
            contract_matrix_case(outcomes, case_outcomes),
        ]
    )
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
    passed_scenarios = [entry for entry in scenarios if entry["outcome"] == run_compat.STATE_PASS]
    passed_cases = [entry for entry in cases if entry["outcome"] == "PASS"]
    all_ok = len(passed_scenarios) == len(scenarios) and len(passed_cases) == len(cases)
    receipt = {
        "schema": "hodei-boards/hdb12-receipt@1",
        "program": "PAR-07/HDB-12",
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
            "scenarios_non_pass": [entry["id"] for entry in scenarios if entry["outcome"] != run_compat.STATE_PASS],
            "cases_total": len(cases),
            "cases_pass": len(passed_cases),
            "cases_non_pass": [entry["id"] for entry in cases if entry["outcome"] != "PASS"],
            "all_pass": all_ok,
        },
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
