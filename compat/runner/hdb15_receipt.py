#!/usr/bin/env python3
"""Reproducible HDB-15 (PAR-09) receipt for search and filtering.

Runs every compat/scenarios/hdb15-*.json differential scenario against the
pinned Backlog.md oracle and a candidate binary, then adds audited cases that
contrast the Fuse-compatible core of the candidate with the oracle on a
controlled corpus (RA2-01, RA2-02 and RA2-03).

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
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-15" / "receipt.json"

AC_CONTRACTS = {
    "AC1": {
        "description": "La busqueda reproduce resultados, orden, scores y matches de Fuse del snapshot sobre el corpus caracterizado, incluidos empates y Unicode",
        "scenarios": [
            "hdb15-search",
            "hdb15-search-filters",
            "hdb15-search-parity",
            "hdb15-search-window",
        ],
        "cases": ["ra2_01_fuse_core_without_javascript", "search_order_and_plain_window_parity"],
    },
    "AC2": {
        "description": "Los filtros de labels any/all conservan su semantica por superficie y no se duplican entre CLI y servicios",
        "scenarios": ["hdb15-search-filters", "hdb15-search-parity"],
        "cases": ["ra2_02_label_modes_per_surface", "search_boundary_parity"],
    },
    "AC3": {
        "description": "schemaVersion, kind, nombres, nulls, paths, arrays y los campos condicionales total y nextSkip coinciden para las ordenes de lectura inventariadas",
        "scenarios": ["hdb15-search", "hdb15-search-filters", "hdb15-search-parity"],
        "cases": ["ra2_03_result_kinds_and_json_contract"],
    },
    "AC4": {
        "description": "Los resultados de docs, decisiones y tareas mantienen tipo y procedencia, y el alcance es el de la copia de trabajo",
        "scenarios": [
            "hdb15-search",
            "hdb15-search-filters",
            "hdb15-search-parity",
            "hdb15-search-window",
        ],
        "cases": ["ra2_03_result_kinds_and_json_contract"],
    },
    "AC5": {
        "description": "La comparacion con consulta vacia, typo, ID abreviado, filtro combinado y resultado paginado no deja discrepancias sin explicar",
        "scenarios": [
            "hdb15-search",
            "hdb15-search-filters",
            "hdb15-search-parity",
            "hdb15-search-window",
        ],
        "cases": [
            "ra2_01_fuse_core_without_javascript",
            "search_boundary_parity",
            "search_order_and_plain_window_parity",
        ],
    },
    "AC6": {
        "description": "No hay una implementacion alternativa de busqueda: el ranking es el de Fuse y el candidato no ofrece un perfil incompatible",
        "scenarios": ["hdb15-search", "hdb15-search-parity"],
        "cases": ["ra2_01_fuse_core_without_javascript"],
    },
    "AC7": {
        "description": "El nucleo Bitap y el scoring estan portados con su procedencia y el aviso Apache-2.0 de Fuse; el adaptador withRust no se usa como sustitucion",
        "scenarios": [],
        "cases": ["ra2_01_fuse_core_without_javascript"],
    },
    "AC8": {
        "description": "La busqueda se contrasta sobre Task y SearchEntity reales con keys y pesos, threshold 0.35, includeMatches, Unicode, empates, rangos y ranking del baseline, sin fallback JS",
        "scenarios": [
            "hdb15-search",
            "hdb15-search-filters",
            "hdb15-search-parity",
            "hdb15-search-window",
        ],
        "cases": [
            "ra2_01_fuse_core_without_javascript",
            "ra2_02_label_modes_per_surface",
            "search_boundary_parity",
            "search_order_and_plain_window_parity",
        ],
    },
    "AC9": {
        "description": "El nucleo reutilizado del ejemplo de Fuse esta separado de napi y del wrapper generado, y se publica que logica se ha reutilizado, completado y verificado",
        "scenarios": [],
        "cases": ["ra2_01_fuse_core_without_javascript"],
    },
}

LIMITATIONS = [
    "El upstream no expone la semantica de labels any en la CLI: 'task list --labels' exige todas las etiquetas y el comando 'search' no tiene opcion de labels. La semantica any del matcher compartido se cubre con el test de Rust crates/hodei-boards/tests/search_filters.rs, no con una comparacion diferencial.",
    "El JSON del comando 'search' del upstream no publica score ni matches: solo publica tipo y resumen. Los scores y los rangos se comparan en la salida de texto y en los vectores del nucleo, no en el JSON.",
    "El port cubre las claves, el umbral, la normalizacion de pesos y el rango de coincidencias del indice de tareas. No cubre la busqueda extendida, la busqueda por token ni el indice invertido de Fuse.js, que el snapshot no usa.",
    "La plegatura de diacriticos del port cubre el rango latino; el original pliega todas las marcas combinantes. La opcion ignoreDiacritics esta desactivada en la configuracion que usa Backlog.md, asi que la diferencia no es observable en el snapshot.",
    "El comparador de empates reproduce el orden por indice de documento de Fuse.js; un empate de puntuacion exacto se resuelve por la posicion en el corpus, que en el snapshot es el orden numerico de ID de las tareas (sortByTaskId), no el orden alfabetico de rutas.",
    "El desempate final de IDs con las mismas partes numericas reproduce la colacion base con orden numerico del original para ASCII y el rango latino; otros alfabetos usan el orden de puntos de codigo y no se cubren con comparacion diferencial.",
    "El parseo de --limit, --max-count y --skip acepta enteros enormes saturando su valor al maximo representable: para cualquier lista real el resultado es el mismo que el del original, pero no se reproduce el redondeo de coma flotante de JavaScript en valores intermedios gigantes.",
    "rust-anything no se ejecuto en esta sesion: el nucleo se portó desde el codigo de Fuse.js 7.5.0 fijado en el lock, y el adaptador withRust del ejemplo no se uso porque delega objetos, keys ponderadas e includeMatches al Fuse original.",
    "La ayuda --help del port mantiene el estilo conciso del producto y no reproduce el texto del original; la comparacion diferencial de esta superficie no cubre la ayuda, solo el comportamiento y los mensajes de error.",
    "El upstream expone tambien 'workspace doc search'; el port no tiene superficie de workspace en este corte, asi que ese nodo del inventario sigue sin entrega.",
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
    scenarios = sorted(SCENARIO_DIR.glob("hdb15-*.json"))
    if not scenarios:
        raise SystemExit("no hdb15 scenarios found")
    return [
        {**json.loads(path.read_text(encoding="utf-8")), "_path": path.relative_to(REPO_ROOT).as_posix()}
        for path in scenarios
    ]


def scenario_results(lock_path: Path, candidate_bin: str, oracle_bin: str | None) -> list[dict[str, Any]]:
    results: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory(prefix="hodei-hdb15-receipt-") as temporary:
        evidence_root = Path(temporary)
        for path in sorted(SCENARIO_DIR.glob("hdb15-*.json")):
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


def config_text() -> str:
    return (
        'project_name: "HDB15 Audit"\ndefault_status: "To Do"\n'
        'statuses: ["To Do", "In Progress", "Done"]\nlabels: ["backend", "ui", "auth"]\n'
        'priorities: ["High", "Medium", "Low"]\ntypes: ["bug", "feature", "chore"]\n'
        'date_format: "yyyy-mm-dd"\ntask_prefix: "task"\nauto_commit: false\n'
        "filesystem_only: true\n"
    )


def task_markdown(task_id: str, title: str, **extra: str) -> str:
    labels = extra.get("labels", "")
    assignee = extra.get("assignee", "")
    dependencies = extra.get("dependencies", "[]")
    modified = extra.get("modified_files", "")
    body = extra.get("body", f"{title} body.")
    frontmatter = [
        "---",
        f"id: {task_id}",
        f"title: {title}",
        "status: To Do",
    ]
    if assignee:
        frontmatter.append(f"assignee:\n  - {assignee}")
    frontmatter.append("created_date: '2026-01-01T00:00:00Z'")
    if labels:
        frontmatter.append("labels:\n" + "\n".join(f"  - {label}" for label in labels.split(",")))
    frontmatter.append(f"dependencies: {dependencies}")
    if modified:
        frontmatter.append("modified_files:\n" + "\n".join(f"  - {path}" for path in modified.split(",")))
    frontmatter.append("---")
    return "\n".join(frontmatter) + f"\n\n## Description\n\n{body}\n"


def prepare_project(root: Path) -> None:
    for directory in ["backlog/tasks", "backlog/docs", "backlog/decisions"]:
        (root / directory).mkdir(parents=True, exist_ok=True)
    (root / "backlog/config.yml").write_text(config_text(), encoding="utf-8")


def run_binary(
    binary: str,
    args: list[str],
    root: Path,
    env_overrides: dict[str, str] | None = None,
) -> dict[str, Any]:
    env = audit_environment()
    if env_overrides:
        env.update(env_overrides)
    process = subprocess.run(
        [binary, *args],
        cwd=root,
        env=env,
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


def compare_runs(candidate: dict[str, Any], oracle: dict[str, Any]) -> list[str]:
    differences: list[str] = []
    if candidate["exit_code"] != oracle["exit_code"]:
        differences.append(
            f"exit code differs: {candidate['exit_code']} != {oracle['exit_code']}"
        )
    if candidate["stdout"] != oracle["stdout"]:
        differences.append("stdout differs")
    if candidate["stderr"] != oracle["stderr"]:
        differences.append("stderr differs")
    return differences


def build_core_project(root: Path) -> None:
    prepare_project(root)
    tasks = root / "backlog" / "tasks"
    (tasks / "task-1 - Authentication Service.md").write_text(
        task_markdown(
            "TASK-1",
            "Authentication Service",
            labels="backend,auth",
            assignee="ana",
            modified_files="src/auth.rs",
            body="Handles login and token refresh for the API.",
        ),
        encoding="utf-8",
    )
    (tasks / "task-2 - Busqueda Unicode n-tilde.md").write_text(
        task_markdown(
            "TASK-2",
            "Busqueda Unicode \u00f1",
            labels="ui",
            modified_files="src/search.rs",
            body="Busca con acentos y e\u00f1es para validar el indice compartido.",
        ),
        encoding="utf-8",
    )
    (tasks / "task-3 - Authentication Service.md").write_text(
        task_markdown(
            "TASK-3",
            "Authentication Service",
            labels="backend,auth",
            assignee="ana",
            modified_files="src/auth.rs",
            body="Handles login and token refresh for the API.",
        ),
        encoding="utf-8",
    )
    docs = root / "backlog" / "docs"
    (docs / "doc-1 - Arquitectura del Portal.md").write_text(
        "---\nid: doc-1\ntitle: Arquitectura del Portal\ntype: architecture\n"
        "created_date: '2026-01-04T00:00:00Z'\ntags:\n  - portal\n---\n\n"
        "# Arquitectura del Portal\n\nEl portal usa el indice compartido de busqueda con Fuse.\n",
        encoding="utf-8",
    )
    decisions = root / "backlog" / "decisions"
    (decisions / "decision-1 - Adoptar Fuse.md").write_text(
        "---\nid: decision-1\ntitle: Adoptar Fuse para la Busqueda\nstatus: accepted\n"
        "date: '2026-01-05'\n---\n\n## Context\n\nFuse.js aporta ranking estable.\n",
        encoding="utf-8",
    )


def ra2_01_fuse_core_case(candidate_bin: str, oracle_bin: str) -> dict[str, Any]:
    """Contrasts the Fuse-compatible core of the candidate with the oracle."""
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb15-ra201-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        build_core_project(root)
        probes = [
            ["search", "auth", "--plain"],
            ["search", "authentcation", "--plain"],
            ["search", "unicode", "--plain"],
            ["search", "TASK-1", "--plain"],
            ["search", "1", "--plain"],
            ["search", "Busqueda", "--plain"],
            ["search", "--plain"],
            ["search", "auth", "--json"],
        ]
        for args in probes:
            candidate = run_binary(candidate_bin, args, root)
            oracle = run_binary(oracle_bin, args, root)
            differences = compare_runs(candidate, oracle)
            checks.append(
                {
                    "id": f"core-matches-oracle:{' '.join(args)}",
                    "ok": not differences,
                    "differences": differences,
                }
            )
        candidate = run_binary(candidate_bin, ["search", "auth", "--plain"], root)
        oracle = run_binary(oracle_bin, ["search", "auth", "--plain"], root)
        observations["candidate_score_line"] = (
            candidate["stdout"].splitlines()[-1] if candidate["stdout"] else ""
        )
        observations["oracle_score_line"] = (
            oracle["stdout"].splitlines()[-1] if oracle["stdout"] else ""
        )
        checks.append(
            {
                "id": "score-and-order-are-exposed-and-identical",
                "ok": observations["candidate_score_line"] == observations["oracle_score_line"]
                and "[score " in observations["candidate_score_line"],
            }
        )
        binary_header = Path(candidate_bin).read_bytes()[:4]
        is_native_executable = (
            binary_header.startswith(b"\x7fELF")
            or binary_header[:4] in (b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe", b"\xca\xfe\xba\xbe")
            or binary_header[:2] == b"MZ"
        )
        empty_bin = root.parent / "empty-bin"
        empty_bin.mkdir(exist_ok=True)
        without_path = run_binary(
            candidate_bin,
            ["search", "auth", "--plain"],
            root,
            {"PATH": str(empty_bin)},
        )
        observations["without_path"] = {
            "exit_code": without_path["exit_code"],
            "stderr": without_path["stderr"],
            "stdout_matches": without_path["stdout"] == candidate["stdout"],
        }
        checks.append(
            {
                "id": "candidate-does-not-require-javascript",
                "ok": is_native_executable
                and not candidate["stderr"].strip()
                and without_path["exit_code"] == 0
                and without_path["stderr"] == ""
                and without_path["stdout"] == candidate["stdout"],
            }
        )
        tie_args = ["search", "TASK-1", "--plain"]
        candidate_tie = run_binary(candidate_bin, tie_args, root)
        oracle_tie = run_binary(oracle_bin, tie_args, root)
        observations["tie_order"] = [
            line.strip() for line in candidate_tie["stdout"].splitlines() if line.startswith("  ")
        ]

        def score_of_line(line: str) -> str | None:
            marker = "[score "
            if marker not in line:
                return None
            return line.split(marker, 1)[1].split("]", 1)[0]

        tie_scores = [score_of_line(line) for line in observations["tie_order"]]
        checks.append(
            {
                "id": "ties-keep-the-order-of-the-corpus",
                "observations": {"lines": len(observations["tie_order"]), "scores": tie_scores},
                "ok": len(observations["tie_order"]) == 3
                and observations["tie_order"][0].startswith("TASK-1")
                and observations["tie_order"][1].startswith("TASK-2")
                and observations["tie_order"][2].startswith("TASK-3")
                and tie_scores[1] is not None
                and tie_scores[1] == tie_scores[2]
                and candidate_tie["stdout"] == oracle_tie["stdout"],
            }
        )
        fuse_source = (REPO_ROOT / "crates" / "hodei-boards-backlog" / "src" / "fuse.rs").read_text(
            encoding="utf-8"
        )
        manifests = [REPO_ROOT / "Cargo.toml", *sorted((REPO_ROOT / "crates").glob("*/Cargo.toml"))]
        manifest_text = "\n".join(path.read_text(encoding="utf-8").lower() for path in manifests)
        js_tokens = [
            "napi",
            "boa_engine",
            "quickjs",
            "rquickjs",
            "deno_core",
            "deno_runtime",
            "javascriptcore",
            "v8 =",
            "neon =",
        ]
        found_js = [token for token in js_tokens if token in manifest_text]
        with_rust_hits = []
        for source_file in sorted((REPO_ROOT / "crates").rglob("*.rs")):
            text = source_file.read_text(encoding="utf-8")
            if "withRust" in text or "with_rust" in text:
                with_rust_hits.append(source_file.relative_to(REPO_ROOT).as_posix())
        checks.append(
            {
                "id": "provenance-notice-is-present-in-the-ported-source",
                "observations": {"source": "crates/hodei-boards-backlog/src/fuse.rs"},
                "ok": "Fuse.js v7.5.0" in fuse_source
                and "Apache Software License 2.0" in fuse_source
                and "Copyright (c) 2026 Kiro Risk" in fuse_source,
            }
        )
        checks.append(
            {
                "id": "workspace-declares-no-javascript-runtime-dependency",
                "observations": {
                    "manifests": [path.relative_to(REPO_ROOT).as_posix() for path in manifests],
                    "found": found_js,
                },
                "ok": not found_js,
            }
        )
        checks.append(
            {
                "id": "ported-core-is-separated-from-the-with-rust-adapter",
                "observations": {"matches": with_rust_hits},
                "ok": not with_rust_hits,
            }
        )
    return {
        "id": "ra2_01_fuse_core_without_javascript",
        "checks": checks,
        "observations": observations,
        "provenance": {
            "library": "Fuse.js v7.5.0",
            "license": "Apache-2.0",
            "notice": (
                "Fuse.js v7.5.0 - Lightweight fuzzy-search (http://fusejs.io) "
                "Copyright (c) 2026 Kiro Risk (http://kiro.me) All Rights Reserved. "
                "Apache Software License 2.0"
            ),
            "ported_module": "crates/hodei-boards-backlog/src/fuse.rs",
            "reused": [
                "algoritmo Bitap con busqueda exacta previa y calculo de errores",
                "norma de campo por numero de tokens y pesos normalizados de las claves",
                "puntuacion combined como producto de potencias con epsilon en el cero",
                "rangos de coincidencia y su fusion",
            ],
            "completed": [
                "unidades UTF-16 para reproducir los indices del original",
                "portada de la plegatura de diacriticos del rango latino",
                "ordenacion por puntuacion y por indice de documento",
            ],
            "not_used": [
                "adaptador withRust del ejemplo de rust-anything, porque delega objetos, keys ponderadas e includeMatches al Fuse original",
                "napi, wrapper generado y pool de all-cores del ejemplo",
            ],
            "verified_by": [
                "compat/scenarios/hdb15-search.json",
                "compat/scenarios/hdb15-search-filters.json",
                "crates/hodei-boards/tests/search_filters.rs",
            ],
        },
    }


def ra2_02_label_modes_case(candidate_bin: str, oracle_bin: str) -> dict[str, Any]:
    """Checks the label filter semantics of the observable surface."""
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb15-ra202-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        prepare_project(root)
        tasks = root / "backlog" / "tasks"
        (tasks / "task-1 - Uno.md").write_text(
            task_markdown("TASK-1", "Uno", labels="backend,auth"), encoding="utf-8"
        )
        (tasks / "task-2 - Dos.md").write_text(
            task_markdown("TASK-2", "Dos", labels="backend"), encoding="utf-8"
        )
        probes = [
            ["task", "list", "--labels", "backend", "--plain"],
            ["task", "list", "--labels", "backend,auth", "--plain"],
            ["task", "list", "--labels", "backend,ui", "--plain"],
            ["task", "list", "--labels", "auth", "--plain"],
        ]
        for args in probes:
            candidate = run_binary(candidate_bin, args, root)
            oracle = run_binary(oracle_bin, args, root)
            differences = compare_runs(candidate, oracle)
            checks.append(
                {
                    "id": f"label-filter-matches-oracle:{' '.join(args)}",
                    "ok": not differences,
                    "differences": differences,
                }
            )
            observations[" ".join(args)] = candidate["stdout"]
        all_labels = observations.get("task list --labels backend,auth --plain", "")
        checks.append(
            {
                "id": "task-list-requires-every-label",
                "ok": "TASK-1" in all_labels and "TASK-2" not in all_labels,
            }
        )
        single_label = observations.get("task list --labels backend --plain", "")
        checks.append(
            {
                "id": "task-list-single-label-matches-both-tasks",
                "ok": "TASK-1" in single_label and "TASK-2" in single_label,
            }
        )
        missing_label = observations.get("task list --labels backend,ui --plain", "")
        checks.append(
            {
                "id": "task-list-all-mode-rejects-a-missing-label",
                "ok": "TASK-1" not in missing_label and "TASK-2" not in missing_label,
            }
        )
        cli_source = (REPO_ROOT / "crates" / "hodei-boards" / "src" / "cli.rs").read_text(
            encoding="utf-8"
        )
        start = cli_source.find("fn task_list_select")
        end = cli_source.find("\nfn ", start + 1) if start != -1 else -1
        task_list_body = cli_source[start:end if end != -1 else len(cli_source)] if start != -1 else ""
        checks.append(
            {
                "id": "task-list-applies-the-shared-filter-matcher",
                "observations": {"source": "crates/hodei-boards/src/cli.rs::task_list_select"},
                "ok": start != -1
                and "matches_task_filters" in task_list_body
                and "TaskFilterOptions" in task_list_body
                and ".retain(|task| task.status" not in task_list_body
                and "task.priority.as_deref() ==" not in task_list_body,
            }
        )
    return {
        "id": "ra2_02_label_modes_per_surface",
        "checks": checks,
        "observations": observations,
        "semantics": {
            "task list --labels": "all",
            "shared matcher default": "any",
            "single_owner": "crates/hodei-boards-backlog/src/search.rs",
        },
    }


def ra2_03_result_kinds_case(candidate_bin: str, oracle_bin: str) -> dict[str, Any]:
    """Checks the type and provenance of every result kind and the JSON contract."""
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb15-ra203-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        build_core_project(root)
        probes = [
            ["search", "--json"],
            ["search", "--type", "document", "--json"],
            ["search", "--type", "decision", "--json"],
            ["search", "--max-count", "2", "--json"],
            ["search", "--skip", "2", "--json"],
        ]
        for args in probes:
            candidate = run_binary(candidate_bin, args, root)
            oracle = run_binary(oracle_bin, args, root)
            differences = compare_runs(candidate, oracle)
            checks.append(
                {
                    "id": f"json-contract-matches-oracle:{' '.join(args)}",
                    "ok": not differences,
                    "differences": differences,
                }
            )
            observations[" ".join(args)] = candidate["stdout"]
        document = json.loads(observations["search --json"])
        kinds = [entry["type"] for entry in document["results"]]
        checks.append(
            {
                "id": "every-result-kind-keeps-its-type",
                "ok": kinds == ["task", "task", "task", "document", "decision"],
            }
        )
        checks.append(
            {
                "id": "json-document-carries-schema-version-and-kind",
                "ok": document["schemaVersion"] == 1 and document["kind"] == "search",
            }
        )
        checks.append(
            {
                "id": "untruncated-json-has-no-total-or-next-skip",
                "ok": "total" not in document and "nextSkip" not in document,
            }
        )
        paged = json.loads(observations["search --max-count 2 --json"])
        checks.append(
            {
                "id": "truncated-json-reports-total-and-next-skip",
                "ok": paged.get("total") == 5 and paged.get("nextSkip") == 2,
            }
        )
        skipped = json.loads(observations["search --skip 2 --json"])
        checks.append(
            {
                "id": "skipped-json-reports-total-and-null-next-skip",
                "ok": skipped.get("total") == 5 and skipped.get("nextSkip") is None,
            }
        )
    return {
        "id": "ra2_03_result_kinds_and_json_contract",
        "checks": checks,
        "observations": observations,
    }


def search_boundary_parity_case(candidate_bin: str, oracle_bin: str) -> dict[str, Any]:
    """Contrasts the boundary of the search surface with the oracle.

    The four conditions of the closure of this cut live here: the document
    search, the task-only filters without the task type, the named types that
    are not supported and the status that is not validated.
    """
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb15-boundary-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        build_core_project(root)
        (root / "backlog" / "docs" / "notas de despliegue.md").write_text(
            "# Notas de despliegue\n\nEl despliegue usa el indice compartido de busqueda.\n",
            encoding="utf-8",
        )
        def probe_key(args: list[str]) -> str:
            return " ".join(args)

        probes = [
            ["doc", "search", "arquitectura"],
            ["doc", "search", "notas"],
            ["doc", "search", "zzznotfound"],
            ["doc", "search", "notas", "--limit", "1"],
            ["doc", "search", "notas", "--limit", "0"],
            ["search", "auth", "--task-type", "bug", "--type", "document", "--plain"],
            ["search", "auth", "--project", "portal", "--type", "document", "--plain"],
            ["search", "auth", "--type", "bogus", "--plain"],
            ["search", "--type", "bogus", "--plain"],
            ["search", "--status", "Not A Status", "--plain"],
            ["search", "one", "two"],
            ["search", "--type", "task,document", "--plain"],
            ["search", "auth", "--type", "task,bogus", "--plain"],
            ["search", "--type", "", "--plain"],
            ["search", "--type", " task ", "--plain"],
            ["search", "auth", "--type", "task,document", "--plain"],
            ["search", "--type", "task", "--type", "document", "--plain"],
            ["search", "--type", "task", "--type", "bogus", "--plain"],
            ["search", "--type", "", "--task-type", "bug", "--plain"],
            ["search", "--count", "--json", "--max-count", "2"],
            ["search", "--", "auth"],
            ["search", "--", "--auth"],
            ["doc", "search", "--", "notas"],
            ["doc", "search"],
            ["doc", "search", "--count"],
            ["doc", "search", ""],
            ["doc", "search", "notas", "-l1"],
            ["doc", "search", "notas", "-l=1"],
            ["search", "--status", ",,", "--plain"],
            ["search", "--status", "", "--plain"],
            ["task", "list", "--exclude-status", "Nope", "--plain"],
            ["task", "list", "--exclude-status", "todo", "--plain"],
            ["task", "list", "--status", ",,", "--plain"],
            ["task", "list", "--assignee", "@ana", "--plain"],
            ["task", "list", "--assignee", "ana", "--plain"],
        ]
        runs: dict[str, dict[str, Any]] = {}
        for args in probes:
            candidate = run_binary(candidate_bin, args, root)
            oracle = run_binary(oracle_bin, args, root)
            differences = compare_runs(candidate, oracle)
            checks.append(
                {
                    "id": f"boundary-matches-oracle:{probe_key(args)}",
                    "ok": not differences,
                    "differences": differences,
                }
            )
            runs[probe_key(args)] = candidate
        observations["document_search"] = runs["doc search arquitectura"]["stdout"]
        observations["status_filter"] = runs["search --status Not A Status --plain"]["stdout"]
        observations["unsupported_type"] = runs["search --type bogus --plain"]["stdout"]
        guard = runs["search auth --task-type bug --type document --plain"]
        checks.append(
            {
                "id": "task-type-guard-fails-with-the-message-of-the-snapshot",
                "ok": guard["exit_code"] == 1
                and guard["stderr"]
                == "--task-type filters task results. Include --type task or omit --type.\n",
            }
        )
        guard = runs["search auth --project portal --type document --plain"]
        checks.append(
            {
                "id": "project-guard-fails-with-the-message-of-the-snapshot",
                "ok": guard["exit_code"] == 1
                and guard["stderr"]
                == "--project filters task results. Include --type task or omit --type.\n",
            }
        )
        unsupported = runs["search --type bogus --plain"]
        checks.append(
            {
                "id": "unsupported-type-keeps-every-kind",
                "ok": unsupported["exit_code"] == 0
                and "Tasks:" in unsupported["stdout"]
                and "Documents:" in unsupported["stdout"]
                and "Decisions:" in unsupported["stdout"]
                and "Ignoring unsupported type 'bogus'." in unsupported["stderr"],
            }
        )
        status = runs["search --status Not A Status --plain"]
        checks.append(
            {
                "id": "status-is-not-validated-and-keeps-docs-and-decisions",
                "ok": status["exit_code"] == 0
                and "Tasks:" not in status["stdout"]
                and "Documents:" in status["stdout"]
                and "Decisions:" in status["stdout"],
            }
        )
        document = runs["doc search arquitectura"]
        checks.append(
            {
                "id": "document-search-prints-the-row-and-the-follow-up-command",
                "ok": "doc-1 - Arquitectura del Portal" in document["stdout"]
                and "View: backlog doc view doc-1" in document["stdout"],
            }
        )
        empty = runs["doc search zzznotfound"]
        checks.append(
            {
                "id": "document-search-reports-a-query-without-match",
                "ok": empty["stdout"] == 'No documents found for "zzznotfound".\n',
            }
        )
        limit = runs["doc search notas --limit 0"]
        checks.append(
            {
                "id": "document-search-rejects-a-limit-out-of-range",
                "ok": limit["exit_code"] == 1
                and limit["stderr"]
                == "Invalid limit: 0. Limit must be an integer between 1 and 100.\n",
            }
        )
        comma_type = runs[probe_key(["search", "--type", "task,document", "--plain"])]
        checks.append(
            {
                "id": "type-comma-value-warns-and-falls-back-to-every-kind",
                "ok": comma_type["exit_code"] == 0
                and comma_type["stderr"]
                == "Ignoring unsupported type 'task,document'. Supported: task, document, decision\n"
                and "Tasks:" in comma_type["stdout"]
                and "Documents:" in comma_type["stdout"]
                and "Decisions:" in comma_type["stdout"],
            }
        )
        empty_type = runs[probe_key(["search", "--type", "", "--plain"])]
        checks.append(
            {
                "id": "empty-type-warns-with-the-literal-value-and-falls-back",
                "ok": empty_type["exit_code"] == 0
                and empty_type["stderr"]
                == "Ignoring unsupported type ''. Supported: task, document, decision\n"
                and "Decisions:" in empty_type["stdout"],
            }
        )
        spaced_type = runs[probe_key(["search", "--type", " task ", "--plain"])]
        checks.append(
            {
                "id": "spaced-type-keeps-the-spaces-in-the-warning",
                "ok": spaced_type["exit_code"] == 0
                and spaced_type["stderr"]
                == "Ignoring unsupported type ' task '. Supported: task, document, decision\n"
                and "Decisions:" in spaced_type["stdout"],
            }
        )
        repeated_type = runs[
            probe_key(["search", "--type", "task", "--type", "document", "--plain"])
        ]
        checks.append(
            {
                "id": "repeated-valid-types-accumulate",
                "ok": repeated_type["exit_code"] == 0
                and repeated_type["stderr"] == ""
                and "Tasks:" in repeated_type["stdout"]
                and "Documents:" in repeated_type["stdout"]
                and "Decisions:" not in repeated_type["stdout"],
            }
        )
        mixed_type = runs[
            probe_key(["search", "--type", "task", "--type", "bogus", "--plain"])
        ]
        checks.append(
            {
                "id": "repeated-mixed-types-warn-only-for-the-unsupported-one",
                "ok": mixed_type["exit_code"] == 0
                and mixed_type["stderr"]
                == "Ignoring unsupported type 'bogus'. Supported: task, document, decision\n"
                and "Tasks:" in mixed_type["stdout"]
                and "Documents:" not in mixed_type["stdout"]
                and "Decisions:" not in mixed_type["stdout"],
            }
        )
        count_json = runs[probe_key(["search", "--count", "--json", "--max-count", "2"])]
        checks.append(
            {
                "id": "count-json-is-rejected-with-the-snapshot-message",
                "ok": count_json["exit_code"] == 1
                and count_json["stdout"] == ""
                and count_json["stderr"]
                == "--count cannot be combined with --json. Try 'backlog search --help' for options.\n",
            }
        )
        separator = runs[probe_key(["search", "--", "auth"])]
        checks.append(
            {
                "id": "search-separator-passes-the-query-through",
                "ok": separator["exit_code"] == 0 and "Tasks:" in separator["stdout"],
            }
        )
        doc_separator = runs[probe_key(["doc", "search", "--", "notas"])]
        checks.append(
            {
                "id": "doc-search-separator-passes-the-query-through",
                "ok": doc_separator["exit_code"] == 0
                and "notas de despliegue.md" in doc_separator["stdout"],
            }
        )
        missing_query = runs[probe_key(["doc", "search"])]
        checks.append(
            {
                "id": "doc-search-without-argument-reports-the-missing-query",
                "ok": missing_query["exit_code"] == 1
                and missing_query["stderr"]
                == "error: missing required argument 'query'\nRun with --help to see accepted fields and examples.\n",
            }
        )
        count_missing_query = runs[probe_key(["doc", "search", "--count"])]
        checks.append(
            {
                "id": "doc-search-count-without-argument-reports-the-missing-query",
                "ok": count_missing_query["exit_code"] == 1
                and count_missing_query["stderr"]
                == "error: missing required argument 'query'\nRun with --help to see accepted fields and examples.\n",
            }
        )
        empty_query = runs[probe_key(["doc", "search", ""])]
        checks.append(
            {
                "id": "doc-search-empty-argument-keeps-the-query-required-message",
                "ok": empty_query["exit_code"] == 1
                and empty_query["stderr"]
                == 'Query is required. Provide non-empty text, for example: backlog doc search "architecture"\n',
            }
        )
        attached_limit = runs[probe_key(["doc", "search", "notas", "-l1"])]
        checks.append(
            {
                "id": "doc-search-accepts-an-attached-short-limit",
                "ok": attached_limit["exit_code"] == 0
                and "notas de despliegue.md" in attached_limit["stdout"],
            }
        )
        attached_equals = runs[probe_key(["doc", "search", "notas", "-l=1"])]
        checks.append(
            {
                "id": "doc-search-treats-l-equals-as-an-attached-value",
                "ok": attached_equals["exit_code"] == 1
                and attached_equals["stderr"]
                == "Invalid limit: =1. Limit must be an integer between 1 and 100.\n",
            }
        )
        commas_status = runs[probe_key(["search", "--status", ",,", "--plain"])]
        checks.append(
            {
                "id": "commas-only-status-keeps-docs-and-decisions-without-tasks",
                "ok": commas_status["exit_code"] == 0
                and "Tasks:" not in commas_status["stdout"]
                and "Documents:" in commas_status["stdout"]
                and "Decisions:" in commas_status["stdout"],
            }
        )
        empty_status = runs[probe_key(["search", "--status", "", "--plain"])]
        checks.append(
            {
                "id": "empty-status-keeps-the-unfiltered-list",
                "ok": empty_status["exit_code"] == 0
                and "Tasks:" in empty_status["stdout"]
                and "Documents:" in empty_status["stdout"]
                and "Decisions:" in empty_status["stdout"],
            }
        )
        exclude_invalid = runs[
            probe_key(["task", "list", "--exclude-status", "Nope", "--plain"])
        ]
        checks.append(
            {
                "id": "task-list-validates-exclude-status-like-the-snapshot",
                "ok": exclude_invalid["exit_code"] == 1
                and exclude_invalid["stderr"]
                == "Invalid exclude-status: Nope. Valid statuses are: To Do, In Progress, Done\n",
            }
        )
        exclude_whitespace = runs[
            probe_key(["task", "list", "--exclude-status", "todo", "--plain"])
        ]
        checks.append(
            {
                "id": "task-list-exclude-status-ignores-whitespace-in-the-name",
                "ok": exclude_whitespace["exit_code"] == 0
                and exclude_whitespace["stdout"].strip() == "No tasks found.",
            }
        )
        task_status_commas = runs[probe_key(["task", "list", "--status", ",,", "--plain"])]
        checks.append(
            {
                "id": "task-list-commas-only-status-matches-no-task",
                "ok": task_status_commas["exit_code"] == 0
                and task_status_commas["stdout"].strip() == "No tasks found.",
            }
        )
        assignee_at = runs[probe_key(["task", "list", "--assignee", "@ana", "--plain"])]
        checks.append(
            {
                "id": "task-list-assignee-compares-the-exact-value",
                "ok": assignee_at["exit_code"] == 0
                and assignee_at["stdout"].strip() == "No tasks found.",
            }
        )
        assignee = runs[probe_key(["task", "list", "--assignee", "ana", "--plain"])]
        checks.append(
            {
                "id": "task-list-assignee-matches-the-stored-name",
                "ok": assignee["exit_code"] == 0 and "TASK-1" in assignee["stdout"],
            }
        )
    return {
        "id": "search_boundary_parity",
        "checks": checks,
        "observations": observations,
        "conditions": [
            "doc search con la salida de texto del original",
            "guardas de --task-type y --project sin --type task",
            "caida al conjunto completo de tipos con valores no soportados",
            "--status sin validacion, que conserva docs y decisiones",
            "valores de --type exactos, sin comas ni recorte, con aviso literal",
            "rechazo de --count con --json y del argumento ausente de doc search",
            "separador -- en search y doc search, y valor corto pegado -l1",
            "estado con solo comas y validacion de --exclude-status en task list",
            "filtros compartidos de task list con el matcher del dominio",
        ],
    }


def search_order_and_plain_window_case(candidate_bin: str, oracle_bin: str) -> dict[str, Any]:
    """Contrasts multi-digit corpus order, exact ties, plain grouping and window parsing."""
    checks: list[dict[str, Any]] = []
    observations: dict[str, Any] = {}
    with tempfile.TemporaryDirectory(prefix="hodei-hdb15-order-") as temporary:
        root = Path(temporary) / "work"
        root.mkdir()
        prepare_project(root)
        tasks = root / "backlog" / "tasks"
        entries = [
            ("TASK-1", "Portal API", "Handles portal requests."),
            ("TASK-2", "Empate real", "Same title and body for the tie."),
            ("TASK-3", "Portal UI", "Shows the portal screens."),
            ("TASK-10", "Empate real", "Same title and body for the tie."),
            ("TASK-11", "Portal de pagos", "The payment portal uses the shared index."),
            ("TASK-20", "Portal de clientes", "The customer portal lists the tasks."),
        ]
        for task_id, title, body in entries:
            filename = f"{task_id.lower()} - {title.replace(' ', '-')}.md"
            (tasks / filename).write_text(
                task_markdown(task_id, title, body=body), encoding="utf-8"
            )
        docs = root / "backlog" / "docs"
        (docs / "doc-1 - Arquitectura del Portal.md").write_text(
            "---\nid: doc-1\ntitle: Arquitectura del Portal\ntype: architecture\n"
            "created_date: '2026-01-04T00:00:00Z'\ntags:\n  - portal\n---\n\n"
            "# Arquitectura del Portal\n\nEl portal usa el indice compartido de busqueda.\n",
            encoding="utf-8",
        )
        (docs / "notas de despliegue.md").write_text(
            "# Notas de despliegue\n\nEl portal se despliega con el indice.\n",
            encoding="utf-8",
        )
        decisions = root / "backlog" / "decisions"
        (decisions / "decision-1 - Portal publico.md").write_text(
            "---\nid: decision-1\ntitle: Portal publico con Fuse\nstatus: accepted\n"
            "date: '2026-01-05'\n---\n\n## Context\n\nEl portal publico usa Fuse.\n",
            encoding="utf-8",
        )
        probes = [
            ["search", "--plain"],
            ["search", "--json"],
            ["search", "Empate real", "--plain"],
            ["search", "Empate real", "--json"],
            ["search", "portal", "--plain"],
            ["search", "portal", "--plain", "--max-count", "2"],
            ["search", "portal", "--plain", "--skip", "1", "--max-count", "2"],
            ["search", "portal", "--plain", "--skip", "2", "--max-count", "2"],
            ["search", "portal", "--plain", "--skip", "4", "--max-count", "2"],
            ["search", "portal", "--count", "--max-count", "2"],
            ["search", "--limit", "01", "--plain"],
            ["search", "--limit", "+1", "--plain"],
            ["search", "--max-count", "01", "--plain"],
            ["search", "--skip", "+1", "--plain"],
            ["search", "--limit", "100000000000000000000", "--plain"],
            ["search", "--skip", "100000000000000000000", "--plain"],
            ["task", "list", "--limit", "01", "--plain"],
            ["task", "list", "--max-count", "01", "--plain"],
            ["task", "list", "--skip", "+1", "--plain"],
            ["task", "list", "--skip", "01", "--plain"],
            ["doc", "list", "--max-count", "01", "--plain"],
            ["doc", "list", "--skip", "+1", "--plain"],
            ["doc", "search", "portal", "--max-count", "01"],
            ["doc", "search", "portal", "--skip", "+1"],
            ["doc", "search", "portal", "--max-count", "100000000000000000000"],
        ]
        runs: dict[str, dict[str, Any]] = {}
        for args in probes:
            key = " ".join(args)
            candidate = run_binary(candidate_bin, args, root)
            oracle = run_binary(oracle_bin, args, root)
            differences = compare_runs(candidate, oracle)
            runs[key] = candidate
            checks.append(
                {
                    "id": f"order-window-matches-oracle:{key}",
                    "ok": not differences,
                    "differences": differences,
                }
            )
        observations["empty_query_plain"] = runs["search --plain"]["stdout"]
        observations["tie_plain"] = runs["search Empate real --plain"]["stdout"]
        observations["portal_window_2"] = runs["search portal --plain --max-count 2"]["stdout"]
        observations["portal_window_skip_2"] = runs[
            "search portal --plain --skip 2 --max-count 2"
        ]["stdout"]

        def task_lines(text: str) -> list[str]:
            return [line.strip() for line in text.splitlines() if line.strip().startswith("TASK-")]

        empty_tasks = task_lines(observations["empty_query_plain"])
        checks.append(
            {
                "id": "multi-digit-empty-query-keeps-numeric-corpus-order",
                "observations": {"tasks": empty_tasks},
                "ok": [line.split(" ", 1)[0] for line in empty_tasks]
                == ["TASK-1", "TASK-2", "TASK-3", "TASK-10", "TASK-11", "TASK-20"],
            }
        )
        tie_tasks = task_lines(observations["tie_plain"])
        tie_scores = [
            line.split("[score ", 1)[1].split("]", 1)[0] for line in tie_tasks if "[score " in line
        ]
        checks.append(
            {
                "id": "exact-tie-orders-single-digit-before-multi-digit",
                "observations": {"tasks": tie_tasks, "scores": tie_scores},
                "ok": len(tie_tasks) == 2
                and tie_tasks[0].startswith("TASK-2 ")
                and tie_tasks[1].startswith("TASK-10 ")
                and len(tie_scores) == 2
                and tie_scores[0] == tie_scores[1],
            }
        )
        first_page = observations["portal_window_2"]
        first_tasks = task_lines(first_page)
        checks.append(
            {
                "id": "plain-window-groups-by-type-before-cutting",
                "observations": {"tasks": first_tasks, "stdout": first_page},
                "ok": len(first_tasks) == 2
                and "Tasks:" in first_page
                and "Documents:" not in first_page
                and "Decisions:" not in first_page
                and "Showing 1-2 of" in first_page,
            }
        )
        checks.append(
            {
                "id": "plain-window-pages-follow-type-groups",
                "observations": {"stdout": observations["portal_window_skip_2"]},
                "ok": "Tasks:" in observations["portal_window_skip_2"]
                and "Documents:" not in observations["portal_window_skip_2"]
                and "Showing 3-4 of" in observations["portal_window_skip_2"],
            }
        )
        leading_zero = runs["search --limit 01 --plain"]
        checks.append(
            {
                "id": "limit-rejects-a-leading-zero-with-the-snapshot-message",
                "ok": leading_zero["exit_code"] == 1
                and leading_zero["stderr"]
                == "--limit must be a positive integer (1 or greater). Try 'backlog search --help' for options.\n",
            }
        )
        plus_zero = runs["search --skip +1 --plain"]
        checks.append(
            {
                "id": "skip-rejects-a-plus-sign-with-the-snapshot-message",
                "ok": plus_zero["exit_code"] == 1
                and plus_zero["stderr"]
                == "--skip must be a non-negative integer (0 or greater). Try 'backlog search --help' for options.\n",
            }
        )
        doc_zero = runs["doc search portal --max-count 01"]
        checks.append(
            {
                "id": "doc-search-window-reports-its-own-command-in-the-error",
                "ok": doc_zero["exit_code"] == 1
                and doc_zero["stderr"]
                == "--max-count must be a positive integer (1 or greater). Try 'backlog doc search --help' for options.\n",
            }
        )
        huge_limit = runs["search --limit 100000000000000000000 --plain"]
        checks.append(
            {
                "id": "huge-window-integers-are-accepted-like-the-oracle",
                "ok": huge_limit["exit_code"] == 0 and "Tasks:" in huge_limit["stdout"],
            }
        )
    return {
        "id": "search_order_and_plain_window_parity",
        "checks": checks,
        "observations": observations,
        "conditions": [
            "orden base del corpus de tareas por ID numerico igual que sortByTaskId",
            "empates reales de Fuse entre IDs de uno y de dos digitos",
            "agrupacion por tipo antes de aplicar --skip y --max-count en salida plain",
            "parseo de enteros de ventana con digitos estrictos y enteros enormes",
        ],
    }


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
            "ok": all(
                (contract["scenarios"] or contract["cases"])
                and all(sid in outcomes for sid in contract["scenarios"])
                and all(cid in case_outcomes for cid in contract["cases"])
                for contract in contracts
            ),
        },
        {
            "id": "every-run-is-linked-to-an-ac",
            "ok": set(outcomes)
            == {sid for contract in contracts for sid in contract["scenarios"]}
            and set(case_outcomes)
            == {cid for contract in contracts for cid in contract["cases"]},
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
            "ok": all(isinstance(item, str) and len(item.strip()) >= 30 for item in LIMITATIONS)
            and any("workspace doc search" in item.lower() for item in LIMITATIONS)
            and any("labels any" in item.lower() for item in LIMITATIONS)
            and any("ayuda --help" in item.lower() for item in LIMITATIONS)
            and any("json" in item.lower() and "score" in item.lower() for item in LIMITATIONS),
        },
    ]
    return {
        "id": "search_contract_matrix",
        "checks": checks,
        "contracts": contracts,
        "accepted_discrepancies": LIMITATIONS,
    }


def case_entry(case: dict[str, Any]) -> dict[str, Any]:
    """Turns one audited case into its receipt entry."""
    failed = [check["id"] for check in case["checks"] if not check["ok"]]
    entry: dict[str, Any] = {
        "id": case["id"],
        "outcome": "PASS" if not failed else "FAIL",
        "checks": case["checks"],
        "failed": failed,
    }
    for key, value in case.items():
        if key not in {"id", "checks"}:
            entry[key] = value
    return entry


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
    oracle_bin = oracle["path"]

    scenarios = scenario_results(lock_path, candidate_bin, args.oracle_bin)
    outcomes = {entry["id"]: entry["outcome"] for entry in scenarios}
    raw_cases = [
        ra2_01_fuse_core_case(candidate_bin, oracle_bin),
        ra2_02_label_modes_case(candidate_bin, oracle_bin),
        ra2_03_result_kinds_case(candidate_bin, oracle_bin),
        search_boundary_parity_case(candidate_bin, oracle_bin),
        search_order_and_plain_window_case(candidate_bin, oracle_bin),
    ]
    cases: list[dict[str, Any]] = []
    for case in raw_cases:
        cases.append(case_entry(case))
    case_outcomes = {case["id"]: case["outcome"] for case in cases}
    cases.append(case_entry(contract_matrix_case(outcomes, case_outcomes)))

    passed_scenarios = [entry for entry in scenarios if entry["outcome"] == run_compat.STATE_PASS]
    passed_cases = [entry for entry in cases if entry["outcome"] == "PASS"]
    all_ok = len(passed_scenarios) == len(scenarios) and len(passed_cases) == len(cases)
    receipt = {
        "schema": "hodei-boards/hdb15-receipt@1",
        "program": "PAR-09/HDB-15",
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
            "scenarios_non_pass": [
                entry["id"] for entry in scenarios if entry["outcome"] != run_compat.STATE_PASS
            ],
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
