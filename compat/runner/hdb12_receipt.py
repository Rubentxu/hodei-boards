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
import re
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
RECORD_REPLAY_RECEIPT = REPO_ROOT / "compat" / "evidence" / "hdb-12" / "app-record-replay.json"
TOOL_LOCK = REPO_ROOT / "compat" / "locks" / "rust-anything.lock"
AUDIT_DIR = Path(os.environ.get("HDB12_AUDIT_DIR", tempfile.gettempdir())) / "hodei-hdb12-audit"

# Paths whose content defines the observed candidate behavior and the versioned
# evidence that backs it. Evidence receipts are excluded: refreshing one does
# not change the source under observation.
SOURCE_PATHS = [
    "crates",
    "compat/runner",
    "compat/scenarios",
    "compat/fixtures",
    "Cargo.toml",
    "Cargo.lock",
    "README.md",
    "compat/README.md",
]

BUILD_REVISION = re.compile(r"\(revision ([0-9a-fA-F]+)(-dirty)?, profile ")

BEHAVIOR_SCENARIOS = {
    "COMP-011": ["hdb12-worktree-ids"],
    "COMP-034": [
        "hdb12-autocommit-scope",
        "hdb12-hooks",
        "hdb12-hooks-bypass",
        "hdb12-multi-edit",
    ],
    "COMP-036": [
        "hdb12-commit-failure",
        "hdb12-commit-failure-changed",
        "hdb12-multi-edit-failure",
    ],
    "COMP-046": ["hdb12-callbacks", "hdb12-multi-edit"],
}

# Contract matrix aligned with the authoritative HDB-12 acceptance criteria
# (AC1-AC8, including AC7 [RA2-01] and AC8 [RA2-02]). Every AC maps to the
# scenarios and audited cases that actually observe it.
AC_CONTRACTS = {
    "AC1": {
        "description": "auto_commit false no crea commits; auto_commit true incluye solo las rutas de la operacion y preserva los cambios y el index ajenos",
        "scenarios": ["hdb12-autocommit-scope"],
        "cases": ["ra2_01_autocommit_scope_and_failure_effects"],
    },
    "AC2": {
        "description": "Dos worktrees con tareas sin commit, archivadas y prefijos propios comparten la asignacion de IDs y el create-lock de la referencia",
        "scenarios": ["hdb12-worktree-ids"],
        "cases": ["ra2_02_worktree_ids_and_callbacks"],
    },
    "AC3": {
        "description": "Los callbacks reciben el entorno y las variables del contrato, respetan su momento de ejecucion y la capacidad se expone solo en perfil local confiable",
        "scenarios": ["hdb12-callbacks", "hdb12-multi-edit"],
        "cases": ["ra2_02_worktree_ids_and_callbacks"],
    },
    "AC4": {
        "description": "Un commit o callback fallido produce stdout, stderr, exit y recibo equivalentes, conserva el estado persistido y el cliente distingue un cambio ya aplicado",
        "scenarios": [
            "hdb12-commit-failure",
            "hdb12-commit-failure-changed",
            "hdb12-multi-edit-failure",
            "hdb12-callbacks",
        ],
        "cases": [
            "ra2_01_autocommit_scope_and_failure_effects",
            "ra2_02_worktree_ids_and_callbacks",
            "ra2_05_rollback_and_batch_edit",
        ],
    },
    "AC5": {
        "description": "Las operaciones entre multiples ficheros preservan el conjunto de rutas touched y las comprobaciones pertinentes de Git y hooks",
        "scenarios": [
            "hdb12-autocommit-scope",
            "hdb12-hooks",
            "hdb12-hooks-bypass",
            "hdb12-multi-edit",
        ],
        "cases": [
            "ra2_01_autocommit_scope_and_failure_effects",
            "ra2_05_rollback_and_batch_edit",
        ],
    },
    "AC6": {
        "description": "Las pruebas usan repositorios y remotes locales aislados y no invocan hooks ni credenciales de un checkout real",
        "scenarios": [
            "hdb12-autocommit-scope",
            "hdb12-callbacks",
            "hdb12-commit-failure",
            "hdb12-commit-failure-changed",
            "hdb12-hooks",
            "hdb12-hooks-bypass",
            "hdb12-multi-edit",
            "hdb12-multi-edit-failure",
            "hdb12-worktree-ids",
        ],
        "cases": [
            "ra2_01_autocommit_scope_and_failure_effects",
            "ra2_02_worktree_ids_and_callbacks",
            "ra2_03_concurrent_writers",
            "ra2_05_rollback_and_batch_edit",
        ],
    },
    "AC7": {
        "description": "RA2-01: la grabacion y el replay se ejecutan en repositorios Git efimeros y agregan al mismo caso HEAD, refs, index, working tree, hooks y worktrees pertinentes",
        "scenarios": ["hdb12-autocommit-scope", "hdb12-hooks", "hdb12-worktree-ids"],
        "cases": [
            "ra2_01_autocommit_scope_and_failure_effects",
            "ra2_02_worktree_ids_and_callbacks",
            "ra2_04_record_replay_receipt",
        ],
        "receipts": ["compat/evidence/hdb-12/app-record-replay.json"],
        "instrument": "rust-anything app record + app replay sobre casos PAR-07 en repositorios Git efimeros",
    },
    "AC8": {
        "description": "RA2-02: una carrera entre procesos y el fallo de commit despues de persistir un archivo conservan sus resultados y divergencias detectables",
        "scenarios": [
            "hdb12-commit-failure",
            "hdb12-commit-failure-changed",
            "hdb12-multi-edit-failure",
        ],
        "cases": ["ra2_03_concurrent_writers", "ra2_05_rollback_and_batch_edit"],
    },
}

LIMITATIONS = [
    "El perfil Hosted de callbacks se verifica en tests Rust (fail-closed sin spawn de sh -c); la CLI diferencial usa el perfil local compatible, igual que el oraculo en ejecucion local.",
    "AC7 (RA2-01) queda cubierta por dos instrumentos distintos y separables: el comparador diferencial del producto (escenarios hdb12-* y casos auditados ra2_01/ra2_02/ra2_03/ra2_05) y la grabacion/replay de rust-anything sobre los casos PAR-07 en repositorios Git efimeros, versionada en compat/evidence/hdb-12/app-record-replay.json. El replay original-contra-original solo caracteriza al original grabado y no acredita avance Rust: el avance Rust lo aporta el replay contra el candidato Rust. El recibo del instrumento declara instrument_scope (que prueba y que no). La captura de archivos regulares de rust-anything no se presenta como prueba de HEAD, refs, index, working tree, hooks ni worktrees: esos efectos se agregan por caso en el canal git_effects de ese recibo en una tercera ejecucion del caso.",
    "La atribucion del recibo del instrumento es por fuente, no por digest de binario: la revision embebida por build.rs en --version debe ser un commit limpio alcanzable desde HEAD, sin cambios fuente entre esa revision y HEAD en crates, compat/runner, compat/scenarios, compat/fixtures, Cargo.toml, Cargo.lock, README.md y compat/README.md (compat/evidence excluido), y el binario candidato bajo prueba debe declarar una revision limpia de la misma fuente. Los SHA-256 del candidato registrado y del actual quedan como datos observados; la revision y el perfil embebidos hacen que el digest cambie entre revisiones aunque el comportamiento no cambie.",
    "AC2: el create-lock compartido entre worktrees se resuelve bajo el directorio comun de Git (create_lock_path), de modo que dos worktrees usan el mismo lock; la cobertura es por codigo y por el escenario y el test de asignacion de IDs entre worktrees, sin una prueba negativa adicional de contencion entre dos worktrees.",
    "AC8 (RA2-02) queda cubierta con una carrera real entre dos procesos concurrentes sobre un repositorio efimero (caso ra2_03), contrastada contra el oraculo en el mismo fixture, mas el fallo de commit con el fichero ya persistido (hdb12-commit-failure, hdb12-commit-failure-changed y hdb12-multi-edit-failure, casos ra2_01 y ra2_05). Esa carrera se reproduce caso a caso, no como una serie grabada y replayed.",
    "Worktrees: se prueba asignacion compartida en worktrees locales anidados y reserva de IDs archivados; la lectura entre ramas/remotos y la ausencia global de conflictos pertenecen a PAR-08/HDB-13.",
    "Los hashes de commit y objetos Git difieren por fechas; la observacion Git normaliza commits por subject/name-status y el indice por digest de contenido normalizado, no por blob SHA crudo.",
    "El escenario hdb12-commit-failure-changed cubre de forma diferencial un hook pre-commit que modifica el fichero creado y aborta el commit; el caso ra2_03 sigue ejecutando de forma auditada sus hooks de modificacion concurrente sobre el repositorio efimero, con el candidato y el oraculo en el mismo fixture.",
    "La carrera sobre el mismo registro se rechaza en capas distintas: el candidato la detecta al stagear (indice de Git ocupado) y el oraculo al tomar el lock de tarea. La clase de resultado observada coincide (un escritor con exito, un rechazo explicito, un commit y arbol limpio), pero el mensaje del rechazo no es el mismo.",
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


def parse_build_version(version: str | None) -> dict[str, Any]:
    """Extracts the embedded revision and dirtiness from a --version line."""
    match = BUILD_REVISION.search(version) if isinstance(version, str) else None
    if match is None:
        return {"revision": None, "dirty": None}
    return {"revision": match.group(1), "dirty": match.group(2) == "-dirty"}


def git_query(args: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["git", *args], cwd=REPO_ROOT, capture_output=True, text=True)


def resolve_commit(revision: str | None) -> str | None:
    if not revision:
        return None
    result = git_query(["rev-parse", "--verify", "--quiet", f"{revision}^{{commit}}"])
    if result.returncode != 0:
        return None
    return result.stdout.strip() or None


def resolve_head() -> str | None:
    result = git_query(["rev-parse", "--verify", "--quiet", "HEAD"])
    if result.returncode != 0:
        return None
    return result.stdout.strip() or None


def is_ancestor(ancestor: str | None, descendant: str | None) -> bool:
    if not ancestor or not descendant:
        return False
    return git_query(["merge-base", "--is-ancestor", ancestor, descendant]).returncode == 0


def source_changes_since(reference: str | None) -> list[str] | None:
    """Source files that differ between reference and HEAD inside SOURCE_PATHS."""
    if not reference:
        return None
    result = git_query(["diff", "--name-only", reference, "HEAD", "--", *SOURCE_PATHS])
    if result.returncode != 0:
        return None
    return [line for line in result.stdout.splitlines() if line.strip()]


def dirty_source_paths() -> list[str] | None:
    result = git_query(["status", "--porcelain", "--untracked-files=normal", "--", *SOURCE_PATHS])
    if result.returncode != 0:
        return None
    return [line for line in result.stdout.splitlines() if line.strip()]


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


def read_head_file(root: Path, relative: str, env: dict[str, str]) -> str:
    """Content of a file in HEAD, or an empty string when it is not there."""
    result = subprocess.run(
        ["git", "show", f"HEAD:./{relative}"], cwd=root, env=env, capture_output=True, text=True
    )
    return result.stdout if result.returncode == 0 else ""


def run_concurrently(
    binary: str, commands: list[list[str]], root: Path, env: dict[str, str]
) -> list[dict[str, Any]]:
    """Starts every command at once and waits for all of them to finish."""
    processes = []
    for args in commands:
        processes.append(
            (
                args,
                subprocess.Popen(
                    [binary, *args],
                    cwd=root,
                    env=env,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                ),
            )
        )
    results = []
    for args, process in processes:
        stdout, stderr = process.communicate(timeout=120)
        results.append(
            {
                "args": args,
                "exit_code": process.returncode,
                "stdout": stdout.strip(),
                "stderr": stderr.strip(),
            }
        )
    return results


def race_repository(
    binary: str, commands: list[list[str]], env: dict[str, str], seed_task: bool
) -> dict[str, Any]:
    """Runs concurrent writers on one ephemeral repository and observes the result."""
    with tempfile.TemporaryDirectory(prefix="hodei-hdb12-ra203-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        tasks = (
            {"backlog/tasks/task-1 - Raced.md": task_markdown("TASK-1", "Raced")}
            if seed_task
            else {}
        )
        prepare_repo(root, config_text(auto_commit=True, filesystem_only=False), tasks, env)
        results = run_concurrently(binary, commands, root, env)
        return {
            "results": results,
            "status": git(root, ["status", "--porcelain"], env).stdout.strip(),
            "commits": git(root, ["log", "--format=%s"], env).stdout.splitlines(),
            "content": read_head_file(root, "backlog/tasks/task-1 - Raced.md", env),
        }


def modification_race(binary: str, env: dict[str, str]) -> dict[str, Any]:
    """A concurrent writer rewrites the task file while its commit runs."""
    with tempfile.TemporaryDirectory(prefix="hodei-hdb12-ra203-mod-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        relative = "backlog/tasks/task-1 - Raced.md"
        prepare_repo(
            root,
            config_text(auto_commit=True, filesystem_only=False),
            {relative: task_markdown("TASK-1", "Raced")},
            env,
        )
        hook = root / ".git" / "hooks" / "pre-commit"
        hook.parent.mkdir(parents=True, exist_ok=True)
        hook.write_text(
            "#!/bin/sh\nprintf 'status: Forged\\n' > \"$RACE_TARGET\"\nexit 1\n",
            encoding="utf-8",
        )
        hook.chmod(0o755)
        race_env = dict(env)
        race_env["RACE_TARGET"] = str(root / relative)
        before = git(root, ["rev-parse", "HEAD"], env).stdout.strip()
        result = run_bin(binary, root, ["task", "edit", "1", "--status", "In Progress"], race_env)
        after = git(root, ["rev-parse", "HEAD"], env).stdout.strip()
        return {
            "exit_code": result.returncode,
            "stderr": result.stderr.strip(),
            "head_unchanged": before == after,
            "committed": read_head_file(root, relative, env),
            "working": (root / relative).read_text(encoding="utf-8"),
        }


def race_invariants(race: dict[str, Any]) -> bool:
    """Every successful writer is committed, the tree is clean and rejections say why."""
    successes = [entry for entry in race["results"] if entry["exit_code"] == 0]
    failures = [entry for entry in race["results"] if entry["exit_code"] != 0]
    committed_content_is_known = "status: In Progress" in race["content"] or "status: Done" in race["content"]
    return (
        race["status"] == ""
        and len(race["commits"]) == len(successes) + 1
        and all(entry["stderr"] != "" for entry in failures)
        and (committed_content_is_known or not successes)
    )


def ra2_03_case(candidate_bin: str, oracle_bin: str | None) -> dict[str, Any]:
    """Two concurrent writers on one ephemeral repository, candidate against oracle."""
    env = audit_environment()
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}

    create_commands = [["task", "create", "First Writer"], ["task", "create", "Second Writer"]]
    candidate_create = race_repository(candidate_bin, create_commands, env, False)
    oracle_create = (
        race_repository(oracle_bin, create_commands, env, False) if oracle_bin else None
    )
    candidate_identifiers = sorted(
        identifier
        for identifier in ("TASK-1", "TASK-2")
        if any(identifier in entry["stdout"] for entry in candidate_create["results"])
    )
    oracle_identifiers = sorted(
        identifier
        for identifier in ("TASK-1", "TASK-2")
        if any(identifier in entry["stdout"] for entry in oracle_create["results"])
    ) if oracle_create else []
    checks.append(
        {
            "id": "concurrent-creates-commit-both-changes-and-clean-tree",
            "ok": all(entry["exit_code"] == 0 for entry in candidate_create["results"])
            and len(candidate_create["commits"]) == 3
            and candidate_create["status"] == ""
            and candidate_identifiers == ["TASK-1", "TASK-2"],
        }
    )
    checks.append(
        {
            "id": "oracle-concurrent-creases-observe-the-same-result",
            "ok": oracle_create is not None
            and all(entry["exit_code"] == 0 for entry in oracle_create["results"])
            and len(oracle_create["commits"]) == len(candidate_create["commits"])
            and oracle_create["status"] == ""
            and oracle_identifiers == candidate_identifiers,
        }
    )

    edit_commands = [
        ["task", "edit", "1", "--status", "In Progress"],
        ["task", "edit", "1", "--status", "Done"],
    ]
    candidate_edit = race_repository(candidate_bin, edit_commands, env, True)
    oracle_edit = race_repository(oracle_bin, edit_commands, env, True) if oracle_bin else None
    checks.append(
        {
            "id": "concurrent-same-record-race-keeps-one-commit-and-a-clean-tree",
            "ok": race_invariants(candidate_edit),
        }
    )
    checks.append(
        {
            "id": "oracle-concurrent-same-record-race-observe-the-same-invariants",
            "ok": oracle_edit is not None and race_invariants(oracle_edit),
        }
    )
    checks.append(
        {
            "id": "race-divergence-is-explicit-when-it-occurs",
            "ok": all(
                entry["stderr"] != ""
                for race in (candidate_edit, oracle_edit)
                if race is not None
                for entry in race["results"]
                if entry["exit_code"] != 0
            ),
        }
    )

    candidate_modification = modification_race(candidate_bin, env)
    oracle_modification = modification_race(oracle_bin, env) if oracle_bin else None
    checks.append(
        {
            "id": "concurrent-modification-is-rejected-instead-of-committed",
            "ok": candidate_modification["exit_code"] != 0
            and candidate_modification["head_unchanged"]
            and "Forged" not in candidate_modification["committed"]
            and "Forged" in candidate_modification["working"],
        }
    )
    checks.append(
        {
            "id": "oracle-concurrent-modification-is-rejected-as-well",
            "ok": oracle_modification is not None
            and oracle_modification["exit_code"] != 0
            and oracle_modification["head_unchanged"]
            and "Forged" not in oracle_modification["committed"],
        }
    )

    observations["create_race"] = {
        "candidate": candidate_create,
        "oracle": oracle_create,
    }
    observations["same_record_race"] = {
        "candidate": candidate_edit,
        "oracle": oracle_edit,
    }
    observations["modification_race"] = {
        "candidate": candidate_modification,
        "oracle": oracle_modification,
    }
    failed = [check["id"] for check in checks if not check["ok"]]
    return {
        "id": "ra2_03_concurrent_writers",
        "outcome": "PASS" if not failed else "FAIL",
        "checks": checks,
        "failed": failed,
        "observations": observations,
    }


def ra2_05_case(candidate_bin: str) -> dict[str, Any]:
    """Creation rollback keeps changed files; batch task edits commit per task."""
    env = audit_environment()
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}

    with tempfile.TemporaryDirectory(prefix="hodei-hdb12-ra205-rollback-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        prepare_repo(root, config_text(auto_commit=True, filesystem_only=False), {}, env)
        hook = root / ".git" / "hooks" / "pre-commit"
        hook.parent.mkdir(parents=True, exist_ok=True)
        hook.write_text(
            "#!/bin/sh\nfor f in backlog/tasks/task-1*; do\n  [ -e \"$f\" ] || continue\n"
            "  printf '\\n\\nchanged by hook\\n' >> \"$f\"\ndone\nexit 1\n",
            encoding="utf-8",
        )
        hook.chmod(0o755)
        baseline = git(root, ["rev-parse", "HEAD"], env).stdout.strip()
        created = run_bin(candidate_bin, root, ["task", "create", "Changed Then Failed"], env)
        created_path = root / "backlog/tasks/task-1 - Changed-Then-Failed.md"
        content = created_path.read_text(encoding="utf-8") if created_path.is_file() else ""
        head_after = git(root, ["rev-parse", "HEAD"], env).stdout.strip()
        tracked = git(
            root,
            ["ls-files", "--", "backlog/tasks/task-1 - Changed-Then-Failed.md"],
            env,
        ).stdout.strip()
        checks.append(
            {
                "id": "create-failure-preserves-changed-file-and-reports-it",
                "ok": created.returncode == 1
                and created.stdout == ""
                and created.stderr.startswith(
                    "Task creation failed, and cleanup could not safely remove the changed file at "
                )
                and "Your changes were preserved." in created.stderr
                and "TASK-1 remains in use." in created.stderr
                and "changed by hook" in content
                and "id: TASK-1" in content,
            }
        )
        checks.append(
            {
                "id": "create-failure-restores-index-and-head",
                "ok": head_after == baseline and tracked == "",
            }
        )
        observations["changed_rollback_stderr"] = created.stderr.strip().splitlines()[:1]

    with tempfile.TemporaryDirectory(prefix="hodei-hdb12-ra205-unowned-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        prepare_repo(root, config_text(auto_commit=True, filesystem_only=False), {}, env)
        hook = root / ".git" / "hooks" / "pre-commit"
        hook.parent.mkdir(parents=True, exist_ok=True)
        hook.write_text(
            "#!/bin/sh\nfor f in backlog/tasks/task-1*; do\n  [ -e \"$f\" ] || continue\n"
            "  printf '\\n\\nchanged and restaged\\n' >> \"$f\"\n"
            "  env -u GIT_INDEX_FILE git add \"$f\"\ndone\nexit 1\n",
            encoding="utf-8",
        )
        hook.chmod(0o755)
        baseline = git(root, ["rev-parse", "HEAD"], env).stdout.strip()
        created = run_bin(candidate_bin, root, ["task", "create", "Restaged Then Failed"], env)
        created_path = root / "backlog/tasks/task-1 - Restaged-Then-Failed.md"
        content = created_path.read_text(encoding="utf-8") if created_path.is_file() else ""
        status = git(root, ["status", "--porcelain"], env).stdout
        head_after = git(root, ["rev-parse", "HEAD"], env).stdout.strip()
        checks.append(
            {
                "id": "create-failure-preserves-unowned-index-and-file",
                "ok": created.returncode == 1
                and created.stderr.startswith(
                    "Task creation failed, and Backlog no longer owned the staged entry for "
                )
                and "The task file and staged Git state were preserved, TASK-1 remains in use"
                in created.stderr
                and "changed and restaged" in content
                and 'A  "backlog/tasks/task-1 - Restaged-Then-Failed.md"' in status
                and head_after == baseline,
            }
        )
        observations["unowned_rollback_stderr"] = created.stderr.strip().splitlines()[:1]

    with tempfile.TemporaryDirectory(prefix="hodei-hdb12-ra205-batch-") as temporary:
        base = Path(temporary)
        tasks = {
            "backlog/tasks/task-1 - First.md": task_markdown("TASK-1", "First"),
            "backlog/tasks/task-2 - Second.md": task_markdown("TASK-2", "Second"),
        }
        root = base / "success"
        root.mkdir()
        prepare_repo(root, config_text(auto_commit=True, filesystem_only=False), tasks, env)
        edited = run_bin(candidate_bin, root, ["task", "edit", "1", "2", "--status", "Done"], env)
        subjects = git(root, ["log", "--reverse", "--format=%s"], env).stdout.splitlines()
        contents = [
            (root / relative).read_text(encoding="utf-8")
            for relative in (
                "backlog/tasks/task-1 - First.md",
                "backlog/tasks/task-2 - Second.md",
            )
        ]
        status = git(root, ["status", "--porcelain"], env).stdout
        checks.append(
            {
                "id": "batch-edit-commits-each-task-with-oracle-message",
                "ok": edited.returncode == 0
                and edited.stdout.splitlines() == ["Updated task TASK-1", "Updated task TASK-2"]
                and edited.stderr == ""
                and subjects == [
                    "chore: baseline",
                    "Update task TASK-1",
                    "Update task TASK-2",
                ]
                and all("status: Done" in content for content in contents)
                and status.strip() == "",
            }
        )
        observations["batch_success_subjects"] = subjects
        observations["batch_success_stdout"] = edited.stdout.strip().splitlines()

        failed_root = base / "failure"
        failed_root.mkdir()
        prepare_repo(
            failed_root, config_text(auto_commit=True, filesystem_only=False), tasks, env
        )
        failed_baseline = git(failed_root, ["rev-parse", "HEAD"], env).stdout.strip()
        (failed_root / ".git" / "index.lock").write_text("", encoding="utf-8")
        failed = run_bin(
            candidate_bin, failed_root, ["task", "edit", "1", "2", "--status", "Done"], env
        )
        failed_contents = [
            (failed_root / relative).read_text(encoding="utf-8")
            for relative in (
                "backlog/tasks/task-1 - First.md",
                "backlog/tasks/task-2 - Second.md",
            )
        ]
        failed_head = git(failed_root, ["rev-parse", "HEAD"], env).stdout.strip()
        checks.append(
            {
                "id": "batch-edit-commit-failure-reports-every-task-and-keeps-edits",
                "ok": failed.returncode == 1
                and failed.stdout == ""
                and "Failed to update TASK-1: Git operation 'commit task file " in failed.stderr
                and "Failed to update TASK-2: Git operation 'commit task file " in failed.stderr
                and failed.stderr.count("failed after 3 attempts:") == 2
                and "No changes were applied." not in failed.stderr
                and all("status: Done" in content for content in failed_contents)
                and failed_head == failed_baseline,
            }
        )
        observations["batch_failure_stderr"] = [
            line for line in failed.stderr.splitlines() if line.startswith("Failed to update ")
        ]
    failed = [check["id"] for check in checks if not check["ok"]]
    return {
        "id": "ra2_05_rollback_and_batch_edit",
        "outcome": "PASS" if not failed else "FAIL",
        "checks": checks,
        "failed": failed,
        "observations": observations,
    }


def pinned_tool_commit() -> str:
    """The tool identity fixed by the lock.

    The lock is not valid TOML (its values are unquoted), so the commit is
    read with the pattern the lock itself uses.
    """
    text = TOOL_LOCK.read_text(encoding="utf-8")
    match = re.search(r"^commit\s*=\s*\"?([0-9a-f]{40})\"?\s*$", text, re.MULTILINE)
    return match.group(1) if match else ""


def pinned_tool_binary_sha256() -> str:
    """The tool binary digest fixed by the lock's build verification."""
    text = TOOL_LOCK.read_text(encoding="utf-8")
    match = re.search(r'^binary_sha256\s*=\s*"?([0-9a-f]{64})"?\s*$', text, re.MULTILINE)
    return match.group(1) if match else ""


def display_path(path: Path) -> str:
    try:
        return path.relative_to(REPO_ROOT).as_posix()
    except ValueError:
        return str(path)


def ra2_04_record_replay_receipt(
    candidate_bin: str, app_receipt: Path = RECORD_REPLAY_RECEIPT
) -> dict[str, Any]:
    """AC7 (RA2-01): the record/replay instrument named by the criterion.

    The versioned receipt carries the pinned tool identity, the recorded and
    replayed PAR-07 cases, the candidate digest, the per-case classification
    and the note that the original-against-original replay characterizes the
    recorded original and does not credit Rust progress. Attribution is by
    source: the revision embedded in the recorded candidate must be a clean
    commit reachable from HEAD with no source changes between that revision
    and HEAD, and the candidate binary under test must come from the same
    source. The candidate SHA-256 values are observed, not required to match,
    because the embedded revision changes the digest on every commit.
    """
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    receipt: dict[str, Any] = {}
    exists = app_receipt.is_file()
    if exists:
        receipt = json.loads(app_receipt.read_text(encoding="utf-8"))
    checks.append({"id": "record-replay-receipt-versioned", "ok": exists})
    pinned = pinned_tool_commit()
    pinned_digest = pinned_tool_binary_sha256()
    tool = receipt.get("tool", {}) if isinstance(receipt.get("tool"), dict) else {}
    checks.append(
        {
            "id": "record-replay-uses-the-pinned-tool",
            "ok": pinned != ""
            and tool.get("pinned_commit") == pinned
            and tool.get("sha256") == pinned_digest
            and pinned_digest != "",
        }
    )
    checks.append(
        {
            "id": "record-replay-outcome-is-pass",
            "ok": receipt.get("outcome") == "PASS",
        }
    )
    classifications = receipt.get("classification", {}).get("cases", {})
    inputs = receipt.get("inputs", {}).get("cases", [])
    checks.append(
        {
            "id": "record-replay-classifies-every-par07-case-pass",
            "ok": bool(inputs)
            and sorted(classifications) == sorted(inputs)
            and all(value == "PASS" for value in classifications.values()),
        }
    )
    counted = receipt.get("git_effects", {}).get("classifications", {})
    checks.append(
        {
            "id": "record-replay-git-effects-are-all-pass",
            "ok": bool(inputs)
            and isinstance(counted, dict)
            and set(counted) == {"PASS"}
            and counted.get("PASS") == len(inputs),
        }
    )
    note = " ".join(receipt.get("original_vs_original", {}).get("note", "").split())
    checks.append(
        {
            "id": "record-replay-declares-that-the-original-replay-does-not-credit-rust",
            "ok": "no acredita avance Rust" in note,
        }
    )
    scope = receipt.get("instrument_scope")
    checks.append(
        {
            "id": "record-replay-declares-instrument-scope",
            "ok": isinstance(scope, dict)
            and bool(scope.get("proves"))
            and bool(scope.get("does_not_prove")),
        }
    )
    git_cases = receipt.get("git_effects", {}).get("cases", [])
    checks.append(
        {
            "id": "record-replay-aggregates-git-effects-per-case",
            "ok": bool(git_cases)
            and all(
                "git" in entry.get("original", {}) and "git" in entry.get("candidate", {})
                for entry in git_cases
            ),
        }
    )
    candidate_recorded = receipt.get("candidate") if isinstance(receipt.get("candidate"), dict) else {}
    checks.append(
        {
            "id": "record-replay-reports-the-candidate-digest",
            "ok": bool(candidate_recorded.get("sha256")) and bool(candidate_recorded.get("version")),
        }
    )

    candidate_digest = sha256_file(Path(candidate_bin))
    current_candidate_version = candidate_version(candidate_bin)
    recorded_version = candidate_recorded.get("version")
    head_revision = resolve_head()

    recorded_build = parse_build_version(recorded_version)
    recorded_commit = resolve_commit(recorded_build["revision"])
    recorded_clean = recorded_build["dirty"] is False
    recorded_reachable = is_ancestor(recorded_commit, head_revision)
    recorded_source_changes = source_changes_since(recorded_commit)
    working_tree_source_changes = dirty_source_paths()

    current_build = parse_build_version(current_candidate_version)
    current_bin_commit = resolve_commit(current_build["revision"])
    current_bin_clean = current_build["dirty"] is False
    current_bin_source_changes = source_changes_since(current_bin_commit)

    checks.append(
        {
            "id": "record-replay-revision-is-reachable-from-head",
            "ok": recorded_clean and recorded_commit is not None and recorded_reachable,
        }
    )
    checks.append(
        {
            "id": "record-replay-observed-the-same-source",
            "ok": (
                recorded_clean
                and recorded_commit is not None
                and recorded_reachable
                and recorded_source_changes == []
                and working_tree_source_changes == []
                and current_bin_clean
                and current_bin_commit is not None
                and current_bin_source_changes == []
            ),
        }
    )
    observations["receipt_path"] = display_path(app_receipt)
    observations["record_outcome"] = receipt.get("outcome")
    observations["classifications"] = classifications
    observations["git_effects_classifications"] = counted
    observations["tool"] = tool.get("name")
    observations["tool_version"] = tool.get("version")
    observations["tool_pinned_commit"] = tool.get("pinned_commit")
    observations["tool_sha256"] = tool.get("sha256")
    observations["lock_binary_sha256"] = pinned_digest
    observations["tool_sha256_matches_lock"] = tool.get("sha256") == pinned_digest
    observations["recorded_candidate_sha256"] = candidate_recorded.get("sha256")
    observations["candidate_sha256"] = candidate_digest
    observations["candidate_sha256_changed_since_instrument"] = (
        candidate_recorded.get("sha256") != candidate_digest
    )
    observations["recorded_build_version"] = recorded_version
    observations["recorded_revision"] = recorded_build["revision"]
    observations["recorded_revision_commit"] = recorded_commit
    observations["current_head_revision"] = head_revision
    observations["current_candidate_build_version"] = current_candidate_version
    observations["current_candidate_revision"] = current_build["revision"]
    observations["current_candidate_revision_commit"] = current_bin_commit
    observations["instrument_revision_reachable_from_head"] = recorded_reachable
    observations["source_paths"] = SOURCE_PATHS
    observations["recorded_source_changes"] = recorded_source_changes
    observations["working_tree_source_changes"] = working_tree_source_changes
    observations["current_candidate_source_changes"] = current_bin_source_changes
    observations["what_the_instrument_proves"] = scope
    failed = [check["id"] for check in checks if not check["ok"]]
    return {
        "id": "ra2_04_record_replay_receipt",
        "outcome": "PASS" if not failed else "FAIL",
        "checks": checks,
        "failed": failed,
        "observations": observations,
    }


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
                "receipts": contract.get("receipts", ["compat/evidence/hdb-12/receipt.json"]),
                "instrument": contract.get(
                    "instrument", "comparador diferencial del producto (compat/runner/run_compat.py)"
                ),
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
            and has_step("hdb12-commit-failure-changed", ["task", "create"])
            and has_step("hdb12-callbacks", ["task", "edit"])
            and has_step("hdb12-multi-edit", ["task", "edit", "1", "2"])
            and has_step("hdb12-multi-edit-failure", ["task", "edit", "1", "2"])
            and has_step("hdb12-hooks", ["task", "create"])
            and has_step("hdb12-worktree-ids", ["task", "create"]),
        },
        {
            "id": "p1-paths-have-dedicated-scenarios",
            "ok": any(
                action.get("action") == "write"
                and action.get("path") == ".git/hooks/pre-commit"
                for action in scenarios.get("hdb12-commit-failure-changed", {}).get(
                    "fixture_prepare", []
                )
            )
            and any(
                action.get("path") == ".git/index.lock"
                for action in scenarios.get("hdb12-multi-edit-failure", {}).get(
                    "fixture_prepare", []
                )
            )
            and has_step("hdb12-multi-edit", ["task", "edit", "1", "2", "--status", "Done"]),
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
    parser.add_argument("--app-receipt", default=str(RECORD_REPLAY_RECEIPT))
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
        ra2_03_case(candidate_bin, oracle["path"] if oracle else None),
        ra2_05_case(candidate_bin),
        ra2_04_record_replay_receipt(candidate_bin, Path(args.app_receipt).resolve()),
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
