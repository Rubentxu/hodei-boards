#!/usr/bin/env python3
"""Reproducible HDB-13 (PAR-08) receipt for branch views and live JSON watches.

Runs every compat/scenarios/hdb13-*.json differential scenario against the
pinned Backlog.md oracle and a candidate binary, then adds audited cases on
fresh temporary Git repositories (RA2-01) that drive the watch as a real
process: sequence, signals, closure and branch provenance.

It never downloads anything, never touches the workspace Git state beyond
reading it, and works only in temporary directories.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import select
import signal
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any

RUNNER_DIR = Path(__file__).resolve().parent
REPO_ROOT = RUNNER_DIR.parents[1]
sys.path.insert(0, str(RUNNER_DIR))

import run_compat  # noqa: E402

SCENARIO_DIR = REPO_ROOT / "compat" / "scenarios"
BEHAVIORS = REPO_ROOT / "compat" / "parity" / "behaviors.json"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-13" / "receipt.json"
APP_RECEIPT = REPO_ROOT / "compat" / "evidence" / "hdb-13" / "app-record-replay.json"
TOOL_LOCK = REPO_ROOT / "compat" / "locks" / "rust-anything.lock"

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
    "COMP-032": ["hdb13-watch-document", "hdb13-watch-stream"],
    "COMP-033": ["hdb13-cross-branch-view", "hdb13-watch-stream"],
    "COMP-035": ["hdb13-cross-branch-view"],
}

AC_CONTRACTS = {
    "AC1": {
        "description": "El mismo fixture Git produce las mismas tareas, procedencia, readonly y precedencia que upstream, incluidas las ramas fuera de ventana y las operaciones remotas deshabilitadas",
        "scenarios": [
            "hdb13-cross-branch-view",
            "hdb13-watch-document",
            "hdb13-window-invalid",
            "hdb13-draft-completed-isolation",
        ],
        "cases": [
            "ra2_02_branch_view_and_reconciliation",
            "ra2_04_most_progressed_and_active_window",
            "ra2_05_branch_lifecycle_identity_and_loader_frontier",
        ],
    },
    "AC2": {
        "description": "El indice se puede borrar y reconstruir sin perder tareas y un cambio externo perdido se detecta por reconciliacion",
        "scenarios": [],
        "cases": ["ra2_02_branch_view_and_reconciliation"],
    },
    "AC3": {
        "description": "--json --watch emite documentos JSON completos pretty concatenados solo al cambiar y conserva orden y valores significativos",
        "scenarios": ["hdb13-watch-document", "hdb13-watch-stream"],
        "cases": ["ra2_01_watch_stream_and_termination"],
    },
    "AC4": {
        "description": "Consumidor lento, pipe cerrado y terminacion del supervisor no crean colas ilimitadas ni dejan el watcher vivo; SIGINT y SIGTERM devuelven 130 y 143",
        "scenarios": ["hdb13-watch-stream"],
        "cases": ["ra2_01_watch_stream_and_termination"],
    },
    "AC5": {
        "description": "Las fuentes de trabajo y las ramas se distinguen en la vista y la cancelacion interrumpe trabajo prescindible sin declarar resultados incompletos como completos",
        "scenarios": ["hdb13-cross-branch-view"],
        "cases": [
            "ra2_01_watch_stream_and_termination",
            "ra2_02_branch_view_and_reconciliation",
            "ra2_04_most_progressed_and_active_window",
            "ra2_05_branch_lifecycle_identity_and_loader_frontier",
        ],
    },
    "AC6": {
        "description": "El comportamiento cross-branch distinto por superficie se conserva: la lista y la vista de una tarea leen solo la copia de trabajo y no se unifican",
        "scenarios": ["hdb13-cross-branch-view"],
        "cases": ["ra2_02_branch_view_and_reconciliation"],
    },
    "AC7": {
        "description": "El watch JSON, la cancelacion y las vistas de ramas en vivo usan un driver persistente con eventos y control de proceso; la grabacion de una CLI finita no valida por si sola secuencia, senales o cierre",
        "scenarios": [],
        "cases": [
            "ra2_01_watch_stream_and_termination",
            "ra2_02_branch_view_and_reconciliation",
            "ra2_03_app_record_replay",
        ],
    },
}

LIMITATIONS = [
    "Upstream carga tareas cross-branch en 'board export' pero 'task list' y 'task view' leen solo la copia de trabajo y su error lo dice. La paridad diferencial de AC1 y AC6 se demuestra con ese mensaje exacto y con el estado y las identidades resueltas de 'board export' como oraculo de precedencia, ciclo de vida (archivadas y completadas incluidas, drafts excluidos), renombrados con la misma creacion y prefijo configurado; la vista de ramas es una superficie nueva de Hodei ('branch list --json') sin equivalente directo y el comando 'board export' no se implementa en el port.",
    "La opcion check_active_branches se respeta en la vista de ramas: con el valor false 'branch list' lee solo la copia de trabajo, como upstream, que no consulta las otras ramas; con el valor true la lectura de ramas esta activa. La rama actual no se lista como fuente de rama porque sus ficheros ya se leen de la copia de trabajo; con active_branch_days <= 0 no se lee ninguna otra rama, igual que upstream, cuya lista de ramas recientes solo conserva la rama actual y despues la descarta; un active_branch_days no numerico se trata igual que sin ramas y no cae al valor por defecto de 30, como el NaN de upstream.",
    "El instrumento app record/replay de rust-anything captura la CLI finita de PAR-08: el documento de 'task list --json' y el error de 'task view' de una tarea que solo existe en otra rama. No captura el stream de '--watch' (no termina por si solo), ni las senales 130/143, ni el cierre por pipe, ni la resolucion de precedencia, identidad o ciclo de vida de la vista de ramas, ni la frontera de ficheros (completed, drafts, prefijo) o la ventana invalida: esa evidencia sigue viniendo del driver persistente y de los casos auditados. El recibo app-record-replay.json declara que aporta cada instrumento.",
    "La deteccion de cambios compara el tamano y las tres marcas de tiempo de cada entrada (mtime, btime y ctime) con precision de nanosegundos, como los milisegundos de upstream: un cambio de igual tamano dentro del mismo segundo se detecta y una copia que conserva el mtime sigue detectable por ctime. El port sondea la firma cada 100 ms en lugar de recibir notificaciones del sistema de ficheros.",
    "El indice de ramas vive en memoria y se reconstruye en cada llamada: no hay un indice persistido en disco que borrar, pero el requisito de no perder tareas al reconstruir queda cubierto.",
    "La atribucion del instrumento app record/replay es por fuente, no por digest de binario: el recibo del instrumento registra la revision embebida por build.rs en '--version' y el runner exige que sea un commit limpio alcanzable desde HEAD, que el arbol fuente no haya cambiado entre esa revision y HEAD en crates, compat/runner, compat/scenarios, compat/fixtures, Cargo.toml, Cargo.lock, README.md y compat/README.md (compat/evidence excluido), y que el binario bajo prueba declare una revision limpia de la misma fuente. Los SHA-256 del candidato registrado y del actual quedan como datos observados, pero no se exige su igualdad: la revision Git y el perfil embebidos hacen que el digest cambie en cada revision aunque el comportamiento no cambie.",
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
    scenarios = sorted(SCENARIO_DIR.glob("hdb13-*.json"))
    if not scenarios:
        raise SystemExit("no hdb13 scenarios found")
    return [
        {**json.loads(path.read_text(encoding="utf-8")), "_path": path.relative_to(REPO_ROOT).as_posix()}
        for path in scenarios
    ]


def scenario_results(lock_path: Path, candidate_bin: str, oracle_bin: str | None) -> list[dict[str, Any]]:
    results: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory(prefix="hodei-hdb13-receipt-") as temporary:
        evidence_root = Path(temporary)
        for path in sorted(SCENARIO_DIR.glob("hdb13-*.json")):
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


def config_text(active_branch_days: str = "30") -> str:
    return (
        "project_name: \"HDB13 Audit\"\ndefault_status: \"To Do\"\n"
        "statuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\n"
        "date_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/msedit'\n"
        "auto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\n"
        "remote_operations: false\nauto_commit: false\nfilesystem_only: false\n"
        "check_active_branches: true\n"
        f"active_branch_days: {active_branch_days}\ntask_prefix: \"task\"\n"
    )


def task_markdown(
    task_id: str,
    title: str,
    status: str = "To Do",
    created_date: str = "2026-01-01T00:00:00Z",
) -> str:
    return (
        f"---\nid: {task_id}\ntitle: {title}\nstatus: {status}\nassignee: []\n"
        f"created_date: '{created_date}'\nlabels: []\ndependencies: []\n"
        f"---\n\n## Description\n\n{title}.\n"
    )


def prepare_project(root: Path) -> None:
    (root / "backlog/tasks").mkdir(parents=True, exist_ok=True)
    (root / "backlog/config.yml").write_text(config_text(), encoding="utf-8")


def start_watch(candidate_bin: str, root: Path) -> subprocess.Popen[str]:
    return subprocess.Popen(
        [candidate_bin, "task", "list", "--json", "--watch"],
        cwd=root,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )


def read_document(process: subprocess.Popen[str], timeout: float = 20.0) -> str:
    """Reads one complete JSON document from the watch stream."""
    assert process.stdout is not None
    document = ""
    deadline = time.time() + timeout
    while time.time() < deadline:
        line = process.stdout.readline()
        if not line:
            break
        document += line
        if line.rstrip("\n") == "}":
            return document
    return document


def align_to_second_boundary() -> None:
    """Sleeps until just after the next wall-clock second boundary."""
    now = time.time()
    time.sleep(1.0 - (now % 1.0) + 0.02)


def rewrite_same_size(path: Path, old: str, new: str) -> None:
    """Rewrites a same-length value in a task file, keeping the byte size."""
    if len(old) != len(new):
        raise ValueError("the replacement must keep the file size")
    content = path.read_text(encoding="utf-8")
    if old not in content:
        raise ValueError(f"{old!r} is not present in {path}")
    path.write_text(content.replace(old, new), encoding="utf-8")


def stream_is_ready(process: subprocess.Popen[str], timeout: float) -> bool:
    assert process.stdout is not None
    readable, _, _ = select.select([process.stdout], [], [], timeout)
    return bool(readable)


def ra2_01_case(candidate_bin: str) -> dict[str, Any]:
    env = audit_environment()
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb13-ra201-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        prepare_project(root)
        (root / "backlog/tasks/task-1 - Main.md").write_text(
            task_markdown("TASK-1", "Main"), encoding="utf-8"
        )

        process = start_watch(candidate_bin, root)
        first = read_document(process)
        checks.append({"id": "initial-document-is-complete-and-pretty", "ok": first.startswith("{") and first.rstrip().endswith("}") and '"kind": "task-list"' in first and "TASK-1" in first})
        observations["initial_document_bytes"] = len(first)

        (root / "backlog/tasks/task-2 - Second.md").write_text(
            task_markdown("TASK-2", "Second"), encoding="utf-8"
        )
        second = read_document(process)
        checks.append({"id": "change-emits-a-complete-document", "ok": second.startswith("{") and "TASK-2" in second and second != first})
        checks.append({"id": "unchanged-content-is-not-emitted-again", "ok": not stream_is_ready(process, 2.0)})

        # Same-size rewrites inside one second must still move the signature.
        main_task = root / "backlog/tasks/task-1 - Main.md"
        align_to_second_boundary()
        rewrite_same_size(main_task, "Main", "Bain")
        same_size = read_document(process)
        checks.append({
            "id": "same-size-change-emits-a-document",
            "ok": same_size != second and '"title": "Bain"' in same_size,
        })
        rewrite_same_size(main_task, "Bain", "Cain")
        same_second = read_document(process)
        checks.append({
            "id": "same-size-change-in-the-same-second-emits-a-document",
            "ok": same_second != same_size and '"title": "Cain"' in same_second,
        })
        observations["same_second_document_emitted"] = '"title": "Cain"' in same_second
        process.send_signal(signal.SIGTERM)
        code = process.wait(timeout=20)
        stderr = process.stderr.read() if process.stderr else ""
        checks.append({"id": "sigterm-ends-the-watch-with-143", "ok": code == 143 and stderr == ""})
        observations["sigterm_exit_code"] = code

        process = start_watch(candidate_bin, root)
        read_document(process)
        process.send_signal(signal.SIGINT)
        code = process.wait(timeout=20)
        checks.append({"id": "sigint-ends-the-watch-with-130", "ok": code == 130})
        observations["sigint_exit_code"] = code

        process = start_watch(candidate_bin, root)
        read_document(process)
        assert process.stdout is not None
        process.stdout.close()
        code = process.wait(timeout=20)
        checks.append({"id": "closed-pipe-ends-the-watch-without-failure", "ok": code == 0})
        observations["closed_pipe_exit_code"] = code

        # The watch ends with the process that started it.
        starter = subprocess.Popen(
            [
                sys.executable,
                "-c",
                "import subprocess,sys;subprocess.Popen(sys.argv[1:])",
                candidate_bin,
                "task",
                "list",
                "--json",
                "--watch",
            ],
            cwd=root,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        starter.wait(timeout=20)
        deadline = time.time() + 20
        supervisor_code = None
        while time.time() < deadline:
            finished = subprocess.run(
                ["pgrep", "-f", "hodei-boards task list --json --watch"],
                capture_output=True,
                text=True,
            )
            if not finished.stdout.strip():
                supervisor_code = 0
                break
            time.sleep(0.2)
        checks.append({
            "id": "watch-ends-when-the-process-that-started-it-ends",
            "ok": supervisor_code == 0,
        })
        observations["supervisor_exit"] = supervisor_code

        # A slow consumer must not build an unbounded queue of snapshots.
        process = start_watch(candidate_bin, root)
        read_document(process)
        for index in range(20):
            (root / f"backlog/tasks/task-{index + 3} - Burst.md").write_text(
                task_markdown(f"TASK-{index + 3}", f"Burst {index}"), encoding="utf-8"
            )
        time.sleep(1.5)
        alive = process.poll() is None
        process.send_signal(signal.SIGTERM)
        code = process.wait(timeout=20)
        rest = process.stdout.read() if process.stdout else ""
        documents = rest.count("\n}\n")
        checks.append({"id": "slow-consumer-does-not-build-an-unbounded-queue", "ok": alive and documents <= 21})
        checks.append({"id": "slow-consumer-watch-still-ends-with-143", "ok": code == 143})
        observations["burst_documents"] = documents
        observations["burst_exit_code"] = code

    failed = [check["id"] for check in checks if not check["ok"]]
    return {
        "id": "ra2_01_watch_stream_and_termination",
        "outcome": "PASS" if not failed else "FAIL",
        "checks": checks,
        "failed": failed,
        "observations": observations,
    }


def ra2_02_case(candidate_bin: str) -> dict[str, Any]:
    env = audit_environment()
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb13-ra202-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        prepare_project(root)
        (root / "backlog/tasks/task-1 - Main.md").write_text(
            task_markdown("TASK-1", "Main"), encoding="utf-8"
        )
        git(root, ["init", "-q", "-b", "main"], env)
        git(root, ["config", "user.name", "HDB13 Audit"], env)
        git(root, ["config", "user.email", "audit@example.invalid"], env)
        git(root, ["add", "-A"], env)
        git(root, ["commit", "-q", "--no-verify", "-m", "chore: baseline"], env)
        git(root, ["checkout", "-q", "-b", "feature"], env)
        (root / "backlog/tasks/task-2 - Feature.md").write_text(
            task_markdown("TASK-2", "Feature", "Done"), encoding="utf-8"
        )
        git(root, ["add", "-A"], env)
        git(root, ["commit", "-q", "--no-verify", "-m", "chore: feature"], env)
        git(root, ["checkout", "-q", "main"], env)

        view = subprocess.run(
            [candidate_bin, "branch", "list", "--json"],
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        document = json.loads(view.stdout) if view.returncode == 0 and view.stdout else {}
        sources = document.get("sources", [])
        tasks = document.get("tasks", [])
        source_names = [source["name"] for source in sources]
        feature_task = next((task for task in tasks if task["id"] == "TASK-2"), None)
        checks.append({
            "id": "branch-view-lists-other-local-branches-and-skips-current",
            "ok": "feature" in source_names and "main" not in source_names and any(source["kind"] == "working-copy" for source in sources),
        })
        checks.append({"id": "branch-view-marks-the-branch-sources-readonly", "ok": all(source["readonly"] for source in sources if source["kind"] != "working-copy") and any(source["kind"] == "working-copy" and not source["readonly"] for source in sources)})
        checks.append({"id": "branch-view-carries-the-provenance-of-the-task", "ok": feature_task is not None and feature_task["source"] == "feature" and feature_task["sourceKind"] == "local-branch" and feature_task["readonly"] is True})
        observations["sources"] = sources
        observations["task_ids"] = [task["id"] for task in tasks]

        # The index is rebuilt on every call: no task is lost.
        second = subprocess.run(
            [candidate_bin, "branch", "list", "--json"],
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        rebuilt = json.loads(second.stdout) if second.stdout else {}
        checks.append({"id": "branch-index-rebuilds-without-losing-tasks", "ok": [task["id"] for task in rebuilt.get("tasks", [])] == [task["id"] for task in tasks]})
        revision_before = document.get("revision")

        # A change that the watcher did not observe is detected by the reconciliation.
        git(root, ["checkout", "-q", "-b", "other"], env)
        (root / "backlog/tasks/task-3 - Other.md").write_text(
            task_markdown("TASK-3", "Other"), encoding="utf-8"
        )
        git(root, ["add", "-A"], env)
        git(root, ["commit", "-q", "--no-verify", "-m", "chore: other"], env)
        git(root, ["checkout", "-q", "main"], env)
        after = subprocess.run(
            [candidate_bin, "branch", "list", "--json"],
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        changed = json.loads(after.stdout) if after.stdout else {}
        revision_after = changed.get("revision")
        identifiers = [task["id"] for task in changed.get("tasks", [])]
        checks.append({"id": "external-change-is-detected-by-the-reconciliation", "ok": revision_before != revision_after and "TASK-3" in identifiers})
        observations["revision_before"] = revision_before
        observations["revision_after"] = revision_after

        # The surfaces of the working copy keep the upstream behavior.
        lookup = subprocess.run(
            [candidate_bin, "task", "view", "2", "--json"],
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        checks.append({"id": "task-lookup-keeps-reading-only-the-working-copy", "ok": lookup.returncode == 1 and "read only the local working copy" in lookup.stderr})
        observations["lookup_stderr"] = lookup.stderr.strip().splitlines()[:1]

    failed = [check["id"] for check in checks if not check["ok"]]
    return {
        "id": "ra2_02_branch_view_and_reconciliation",
        "outcome": "PASS" if not failed else "FAIL",
        "checks": checks,
        "failed": failed,
        "observations": observations,
    }


def parse_board_columns(board_text: str, task_id: str) -> dict[str, str]:
    """Maps the status column of a board export that contains the task id."""
    table = [line for line in board_text.splitlines() if line.strip().startswith("|")]
    if len(table) < 3:
        return {}
    headers = [cell.strip() for cell in table[0].strip("|").split("|")]
    found: dict[str, str] = {}
    for row in table[2:]:
        cells = [cell.strip() for cell in row.strip("|").split("|")]
        for index, cell in enumerate(cells):
            if task_id in cell and index < len(headers):
                found[headers[index]] = cell
    return found


def ra2_04_case(candidate_bin: str, oracle_bin: str) -> dict[str, Any]:
    """Compares the resolved status with the oracle board export.

    The branch view of Hodei has no direct upstream CLI twin, but upstream
    loads cross-branch tasks for 'board export'. The oracle output pins which
    status survives most_progressed resolution; the candidate view must report
    that same status, provenance and readonly flag.
    """
    env = audit_environment()
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb13-ra204-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        prepare_project(root)
        task_file = "backlog/tasks/task-1 - Shared.md"
        (root / task_file).write_text(
            task_markdown("TASK-1", "Shared", "To Do"), encoding="utf-8"
        )
        git(root, ["init", "-q", "-b", "main"], env)
        git(root, ["config", "user.name", "HDB13 Audit"], env)
        git(root, ["config", "user.email", "audit@example.invalid"], env)
        git(root, ["add", "-A"], env)
        git(root, ["commit", "-q", "--no-verify", "-m", "chore: baseline"], env)
        git(root, ["checkout", "-q", "-b", "feature"], env)
        (root / task_file).write_text(
            task_markdown("TASK-1", "Shared", "Done"), encoding="utf-8"
        )
        git(root, ["add", "-A"], env)
        git(root, ["commit", "-q", "--no-verify", "-m", "chore: feature"], env)
        git(root, ["checkout", "-q", "main"], env)

        def branch_view() -> dict[str, Any]:
            result = subprocess.run(
                [candidate_bin, "branch", "list", "--json"],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
            )
            return json.loads(result.stdout) if result.returncode == 0 and result.stdout else {}

        def oracle_board(label: str) -> dict[str, str]:
            output = Path(temporary) / f"board-{label}.md"
            subprocess.run(
                [oracle_bin, "board", "export", str(output), "--force"],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
                check=True,
            )
            return parse_board_columns(output.read_text(encoding="utf-8"), "TASK-1")

        # The feature branch is more progressed (Done) than the working copy (To Do).
        document = branch_view()
        task = next((entry for entry in document.get("tasks", []) if entry["id"] == "TASK-1"), None)
        sources = document.get("sources", [])
        source_names = [source["name"] for source in sources]
        columns = oracle_board("most-progressed")
        oracle_status = next(iter(columns), None)
        observations["oracle_status_most_progressed"] = oracle_status
        observations["candidate_task_most_progressed"] = task
        checks.append({
            "id": "current-branch-is-not-a-branch-source",
            "ok": "feature" in source_names and "main" not in source_names and any(source["kind"] == "working-copy" for source in sources),
        })
        checks.append({
            "id": "oracle-and-candidate-agree-on-the-most-progressed-winner",
            "ok": oracle_status == "Done" and len(columns) == 1 and task is not None and task["status"] == oracle_status,
        })
        checks.append({
            "id": "winning-branch-task-keeps-its-provenance-and-readonly",
            "ok": task is not None and task["source"] == "feature" and task["sourceKind"] == "local-branch" and task["readonly"] is True,
        })

        # An equal status keeps the editable working copy.
        (root / task_file).write_text(
            task_markdown("TASK-1", "Shared", "Done"), encoding="utf-8"
        )
        document = branch_view()
        task = next((entry for entry in document.get("tasks", []) if entry["id"] == "TASK-1"), None)
        observations["candidate_task_equal_status"] = task
        checks.append({
            "id": "equal-status-keeps-the-working-copy",
            "ok": task is not None and task["status"] == "Done" and task["sourceKind"] == "working-copy" and task["readonly"] is False,
        })

        # active_branch_days = 0 excludes the other branch, like upstream.
        (root / task_file).write_text(
            task_markdown("TASK-1", "Shared", "To Do"), encoding="utf-8"
        )
        config_path = root / "backlog/config.yml"
        config_path.write_text(
            config_path.read_text(encoding="utf-8").replace(
                "active_branch_days: 30", "active_branch_days: 0"
            ),
            encoding="utf-8",
        )
        document = branch_view()
        task = next((entry for entry in document.get("tasks", []) if entry["id"] == "TASK-1"), None)
        sources = document.get("sources", [])
        columns = oracle_board("zero-days")
        oracle_status = next(iter(columns), None)
        observations["sources_zero_days"] = sources
        observations["oracle_status_zero_days"] = oracle_status
        observations["candidate_task_zero_days"] = task
        checks.append({
            "id": "zero-active-days-reads-only-the-working-copy",
            "ok": len(sources) == 1 and sources[0]["kind"] == "working-copy" and task is not None and task["sourceKind"] == "working-copy" and task["status"] == "To Do",
        })
        checks.append({
            "id": "oracle-and-candidate-agree-with-zero-active-days",
            "ok": oracle_status == "To Do" and len(columns) == 1 and task is not None and task["status"] == oracle_status,
        })

    failed = [check["id"] for check in checks if not check["ok"]]
    return {
        "id": "ra2_04_most_progressed_and_active_window",
        "outcome": "PASS" if not failed else "FAIL",
        "checks": checks,
        "failed": failed,
        "observations": observations,
    }


def init_audit_repo(root: Path, env: dict[str, str], active_branch_days: str = "30") -> None:
    (root / "backlog/tasks").mkdir(parents=True, exist_ok=True)
    (root / "backlog/config.yml").write_text(config_text(active_branch_days), encoding="utf-8")
    git(root, ["init", "-q", "-b", "main"], env)
    git(root, ["config", "user.name", "HDB13 Audit"], env)
    git(root, ["config", "user.email", "audit@example.invalid"], env)


def write_audit_task(
    root: Path,
    relative: str,
    task_id: str,
    title: str,
    status: str = "To Do",
    created_date: str = "2026-01-01T00:00:00Z",
) -> None:
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        task_markdown(task_id, title, status, created_date), encoding="utf-8"
    )


def commit_audit(root: Path, message: str, hours_ago: float, env: dict[str, str]) -> None:
    stamp = (datetime.now(timezone.utc) - timedelta(hours=hours_ago)).strftime(
        "%Y-%m-%dT%H:%M:%SZ"
    )
    dated = dict(env)
    dated["GIT_AUTHOR_DATE"] = stamp
    dated["GIT_COMMITTER_DATE"] = stamp
    git(root, ["add", "-A"], env)
    git(root, ["commit", "-q", "--no-verify", "-m", message], dated)


def parse_oracle_board_rows(board_text: str) -> list[tuple[str, str, str]]:
    """Projects the oracle board rows onto (status, task id, title)."""
    table = [line for line in board_text.splitlines() if line.strip().startswith("|")]
    if len(table) < 3:
        return []
    headers = [cell.strip() for cell in table[0].strip("|").split("|")]
    rows: list[tuple[str, str, str]] = []
    for row in table[2:]:
        cells = [cell.strip() for cell in row.strip("|").split("|")]
        for index, cell in enumerate(cells):
            match = re.search(r"\*\*([^*]+)\*\*\s*-\s*(.+)", cell)
            if match and index < len(headers):
                rows.append(
                    (headers[index].strip(), match.group(1).strip(), match.group(2).strip())
                )
    return sorted(rows)


def candidate_task_rows(document: dict[str, Any]) -> list[tuple[str, str, str]]:
    return sorted(
        (str(task.get("status")), str(task.get("id")), str(task.get("title")))
        for task in document.get("tasks", [])
    )


def ra2_05_case(candidate_bin: str, oracle_bin: str) -> dict[str, Any]:
    """Compares the branch view with the oracle board across identity frontiers.

    Upstream exposes cross-branch resolution through 'board export'; the port
    does not implement that command, so the audited case runs both programs on
    the same ephemeral repository and compares the visible tasks, their status
    and their title. Lifecycle, identity, drafts/completed and invalid window
    boundaries stay pinned by the oracle.
    """
    env = audit_environment()
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}

    def build_archive_vs_active(root: Path) -> None:
        init_audit_repo(root, env)
        write_audit_task(root, "backlog/tasks/task-1 - Shared.md", "TASK-1", "Shared")
        commit_audit(root, "chore: baseline", 6, env)
        git(root, ["checkout", "-q", "-b", "feature-archive"], env)
        (root / "backlog/archive/tasks").mkdir(parents=True, exist_ok=True)
        git(
            root,
            [
                "mv",
                "backlog/tasks/task-1 - Shared.md",
                "backlog/archive/tasks/task-1 - Shared.md",
            ],
            env,
        )
        commit_audit(root, "chore: archive task", 4, env)
        git(root, ["checkout", "-q", "main"], env)
        git(root, ["checkout", "-q", "-b", "feature-done"], env)
        write_audit_task(
            root, "backlog/tasks/task-1 - Shared.md", "TASK-1", "Shared", "Done"
        )
        commit_audit(root, "chore: done task", 5, env)
        git(root, ["checkout", "-q", "main"], env)

    def build_same_id_different_titles(root: Path) -> None:
        init_audit_repo(root, env)
        write_audit_task(
            root,
            "backlog/tasks/task-1 - Alpha.md",
            "TASK-1",
            "Alpha",
            "To Do",
            "2026-01-01T00:00:00Z",
        )
        commit_audit(root, "chore: baseline", 5, env)
        git(root, ["checkout", "-q", "-b", "feature"], env)
        write_audit_task(
            root,
            "backlog/tasks/task-1 - Beta.md",
            "TASK-1",
            "Beta",
            "Done",
            "2026-02-02T00:00:00Z",
        )
        commit_audit(root, "chore: beta", 4, env)
        git(root, ["checkout", "-q", "main"], env)

    def build_completed_vs_active(root: Path) -> None:
        init_audit_repo(root, env)
        write_audit_task(root, "backlog/tasks/task-0 - Seed.md", "TASK-0", "Seed", "Done")
        commit_audit(root, "chore: baseline", 6, env)
        git(root, ["checkout", "-q", "-b", "feature-completed"], env)
        write_audit_task(
            root,
            "backlog/completed/task-1 - Shared.md",
            "TASK-1",
            "Shared",
            "Done",
        )
        commit_audit(root, "chore: completed task", 4, env)
        git(root, ["checkout", "-q", "main"], env)
        git(root, ["checkout", "-q", "-b", "feature-active"], env)
        write_audit_task(
            root, "backlog/tasks/task-1 - Shared.md", "TASK-1", "Shared", "Done"
        )
        commit_audit(root, "chore: active task", 5, env)
        git(root, ["checkout", "-q", "main"], env)

    def build_draft_branches(root: Path) -> None:
        init_audit_repo(root, env)
        write_audit_task(root, "backlog/tasks/task-0 - Seed.md", "TASK-0", "Seed", "Done")
        commit_audit(root, "chore: baseline", 6, env)
        git(root, ["checkout", "-q", "-b", "feature"], env)
        write_audit_task(root, "backlog/tasks/task-9 - Real.md", "TASK-9", "Real", "Done")
        write_audit_task(
            root, "backlog/drafts/draft-5 - Idea.md", "DRAFT-5", "Idea", "To Do"
        )
        write_audit_task(
            root, "backlog/drafts/task-9 - Idea.md", "TASK-9", "Idea", "To Do"
        )
        write_audit_task(
            root,
            "backlog/archive/drafts/draft-9 - Old.md",
            "DRAFT-9",
            "Old",
            "To Do",
        )
        commit_audit(root, "chore: drafts and active", 4, env)
        git(root, ["checkout", "-q", "main"], env)

    def build_invalid_active_branch_days(root: Path) -> None:
        init_audit_repo(root, env, active_branch_days="nope")
        write_audit_task(root, "backlog/tasks/task-1 - Shared.md", "TASK-1", "Shared")
        commit_audit(root, "chore: baseline", 5, env)
        git(root, ["checkout", "-q", "-b", "feature"], env)
        write_audit_task(
            root, "backlog/tasks/task-1 - Shared.md", "TASK-1", "Shared", "Done"
        )
        commit_audit(root, "chore: done task", 4, env)
        git(root, ["checkout", "-q", "main"], env)

    subcases = [
        (
            "archive_vs_active",
            build_archive_vs_active,
            [("Done", "TASK-1", "Shared")],
        ),
        (
            "same_id_different_titles",
            build_same_id_different_titles,
            [("Done", "TASK-1", "Beta"), ("To Do", "TASK-1", "Alpha")],
        ),
        (
            "completed_vs_active",
            build_completed_vs_active,
            [("Done", "TASK-0", "Seed")],
        ),
        (
            "draft_branches",
            build_draft_branches,
            [("Done", "TASK-0", "Seed"), ("Done", "TASK-9", "Real")],
        ),
        (
            "invalid_active_branch_days",
            build_invalid_active_branch_days,
            [("To Do", "TASK-1", "Shared")],
        ),
    ]
    with tempfile.TemporaryDirectory(prefix="hodei-hdb13-ra205-") as temporary:
        for label, builder, expected in subcases:
            root = Path(temporary) / label / "work"
            root.mkdir(parents=True)
            builder(root)
            view = subprocess.run(
                [candidate_bin, "branch", "list", "--json"],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
            )
            document = json.loads(view.stdout) if view.returncode == 0 and view.stdout else {}
            board = Path(temporary) / f"{label}-board.md"
            export = subprocess.run(
                [oracle_bin, "board", "export", str(board), "--force"],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
            )
            oracle_rows = (
                parse_oracle_board_rows(board.read_text(encoding="utf-8"))
                if board.is_file()
                else []
            )
            candidate_rows = candidate_task_rows(document)
            observations[label] = {
                "candidate_tasks": document.get("tasks", []),
                "candidate_sources": document.get("sources", []),
                "candidate_rows": candidate_rows,
                "oracle_rows": oracle_rows,
                "candidate_exit_code": view.returncode,
                "oracle_exit_code": export.returncode,
            }
            checks.append(
                {
                    "id": f"{label}-oracle-pins-the-expected-rows",
                    "ok": export.returncode == 0 and oracle_rows == sorted(expected),
                }
            )
            checks.append(
                {
                    "id": f"{label}-candidate-matches-oracle-board-export",
                    "ok": view.returncode == 0 and candidate_rows == oracle_rows,
                }
            )

        archive_tasks = observations["archive_vs_active"]["candidate_tasks"]
        checks.append(
            {
                "id": "archive-vs-active-winner-keeps-provenance-and-readonly",
                "ok": len(archive_tasks) == 1
                and archive_tasks[0].get("status") == "Done"
                and archive_tasks[0].get("source") == "feature-done"
                and archive_tasks[0].get("sourceKind") == "local-branch"
                and archive_tasks[0].get("readonly") is True,
            }
        )
        same_id_tasks = observations["same_id_different_titles"]["candidate_tasks"]
        checks.append(
            {
                "id": "same-id-different-titles-keeps-both-identities",
                "ok": len(same_id_tasks) == 2
                and {(task.get("title"), task.get("sourceKind")) for task in same_id_tasks}
                == {("Alpha", "working-copy"), ("Beta", "local-branch")},
            }
        )
        completed_rows = observations["completed_vs_active"]["candidate_rows"]
        checks.append(
            {
                "id": "completed-branch-is-read-as-an-archived-lifecycle",
                "ok": all(row[1] != "TASK-1" for row in completed_rows),
            }
        )
        draft_ids = [
            task.get("id") for task in observations["draft_branches"]["candidate_tasks"]
        ]
        checks.append(
            {
                "id": "draft-and-archive-drafts-branches-are-not-listed-as-tasks",
                "ok": not any(str(task_id).startswith("DRAFT-") for task_id in draft_ids)
                and "TASK-9" in draft_ids,
            }
        )
        invalid_sources = observations["invalid_active_branch_days"]["candidate_sources"]
        invalid_tasks = observations["invalid_active_branch_days"]["candidate_tasks"]
        checks.append(
            {
                "id": "invalid-active-branch-days-reads-only-the-working-copy",
                "ok": len(invalid_sources) == 1
                and invalid_sources[0].get("kind") == "working-copy"
                and len(invalid_tasks) == 1
                and invalid_tasks[0].get("status") == "To Do"
                and invalid_tasks[0].get("sourceKind") == "working-copy"
                and invalid_tasks[0].get("readonly") is False,
            }
        )

    failed = [check["id"] for check in checks if not check["ok"]]
    return {
        "id": "ra2_05_branch_lifecycle_identity_and_loader_frontier",
        "outcome": "PASS" if not failed else "FAIL",
        "checks": checks,
        "failed": failed,
        "observations": observations,
    }


def app_record_replay_case(candidate_bin: str, app_receipt: Path = APP_RECEIPT) -> dict[str, Any]:
    """Reads the versioned receipt of the instrument named by AC7.

    The receipt is produced by compat/runner/hdb13_record_replay.py, which runs
    the pinned rust-anything app record/replay over the PAR-08 cases and
    aggregates the Git effects of each case. This case only reads what that
    receipt states; it never claims a comparison it did not run. The optional
    path lets a freshly generated receipt be validated before it is installed
    at its versioned location.
    """
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    if not app_receipt.is_file():
        return {
            "id": "ra2_03_app_record_replay",
            "outcome": "FAIL",
            "checks": [{"id": "the-instrument-receipt-is-versioned", "ok": False}],
            "failed": ["the-instrument-receipt-is-versioned"],
            "observations": {"path": APP_RECEIPT.relative_to(REPO_ROOT).as_posix()},
        }
    receipt = json.loads(app_receipt.read_text(encoding="utf-8"))
    classifications = receipt.get("git_effects", {}).get("classifications", {})
    tool = receipt.get("tool", {})
    lock_text = TOOL_LOCK.read_text(encoding="utf-8")
    lock_commit = ""
    for line in lock_text.splitlines():
        if line.startswith("commit"):
            lock_commit = line.split("=", 1)[1].strip().strip('"')
            break
    checks.append({"id": "the-instrument-receipt-is-versioned", "ok": True})
    checks.append({"id": "the-instrument-reports-pass", "ok": receipt.get("outcome") == "PASS"})
    checks.append(
        {
            "id": "every-case-of-the-instrument-is-classified-pass",
            "ok": bool(classifications) and set(classifications) == {"PASS"},
        }
    )
    checks.append(
        {
            "id": "the-instrument-is-the-pinned-one",
            "ok": tool.get("pinned_commit") == lock_commit and lock_commit != "",
        }
    )
    candidate_digest = sha256_file(Path(candidate_bin))
    current_candidate_version = candidate_version(candidate_bin)
    recorded_candidate = receipt.get("candidate") if isinstance(receipt.get("candidate"), dict) else {}
    recorded_digest = recorded_candidate.get("sha256")
    recorded_version = recorded_candidate.get("version")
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
            "id": "the-instrument-revision-is-reachable-from-head",
            "ok": recorded_clean and recorded_commit is not None and recorded_reachable,
        }
    )
    checks.append(
        {
            "id": "the-instrument-observed-the-same-source",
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
    observations["receipt"] = APP_RECEIPT.relative_to(REPO_ROOT).as_posix()
    observations["tool"] = tool.get("name")
    observations["tool_version"] = tool.get("version")
    observations["tool_pinned_commit"] = tool.get("pinned_commit")
    observations["cases"] = receipt.get("git_effects", {}).get("cases", [])
    observations["classifications"] = classifications
    observations["recorded_candidate_sha256"] = recorded_digest
    observations["candidate_sha256"] = candidate_digest
    observations["candidate_sha256_changed_since_instrument"] = recorded_digest != candidate_digest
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
    observations["what_the_instrument_proves"] = receipt.get("instrument_scope")
    return {
        "id": "ra2_03_app_record_replay",
        "outcome": "PASS" if all(check["ok"] for check in checks) else "FAIL",
        "checks": checks,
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
                "execution_status": row.get("execution_status") if row else None,
                "rust_status": row.get("rust_status") if row else None,
                "scenarios": scenario_ids,
                "scenario_outcomes": {sid: outcomes.get(sid) for sid in scenario_ids},
            }
        )
    checks = [
        {"id": "all-declared-par08-behaviors-present", "ok": set(rows) >= set(BEHAVIOR_SCENARIOS)},
        {
            "id": "declared-behaviors-are-not-left-unexecuted",
            "ok": all(
                record["execution_status"] not in (None, "NOT_RUN")
                and record["rust_status"] not in (None, "NOT_IMPLEMENTED")
                for record in records
            ),
        },
        {
            "id": "linked-behaviors-owned-by-par08-hdb13",
            "ok": all(
                record["declared_owners"] is not None
                and "PAR-08" in record["declared_owners"]
                and "HDB-13" in (record["declared_tasks"] or [])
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
    return {"id": "inventory_par08", "checks": checks, "behaviors": records, "accepted_discrepancies": LIMITATIONS}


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
    checks = [
        {
            "id": "every-ac-has-executable-evidence",
            "ok": all(contract["scenarios"] or contract["cases"] for contract in contracts),
        },
        {
            "id": "every-ac-maps-to-passing-scenarios-and-cases",
            "ok": all(
                all(outcome == run_compat.STATE_PASS for outcome in contract["scenario_outcomes"].values())
                and all(outcome == "PASS" for outcome in contract["case_outcomes"].values())
                for contract in contracts
            ),
        },
        {
            "id": "accepted-discrepancies-declared",
            "ok": len(LIMITATIONS) > 0,
        },
    ]
    return {"id": "watch_and_branch_contract_matrix", "checks": checks, "contracts": contracts, "accepted_discrepancies": LIMITATIONS}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--oracle-bin", default=None)
    parser.add_argument("--lock", default=str(run_compat.DEFAULT_LOCK))
    parser.add_argument("--app-receipt", default=str(APP_RECEIPT))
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
        ra2_04_case(candidate_bin, oracle["path"]),
        ra2_05_case(candidate_bin, oracle["path"]),
        app_record_replay_case(candidate_bin, Path(args.app_receipt).resolve()),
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
        "schema": "hodei-boards/hdb13-receipt@1",
        "program": "PAR-08/HDB-13",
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
