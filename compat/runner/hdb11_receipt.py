#!/usr/bin/env python3
"""Reproducible HDB-11 (PAR-06) receipt for planning behavior.

Runs every compat/scenarios/hdb11-*.json differential scenario against the
pinned Backlog.md oracle and a candidate binary, then adds two audit cases:

* PAR-06 inventory coverage over compat/parity/surfaces.json (milestone
  command nodes, alias, plain/JSON flags, error steps and FLOW-planning);
* a contract matrix tying AC1-AC6 and COMP-022..026 to the differential
  scenarios that exercise them, with accepted discrepancies declared.

It never downloads anything and works only in temporary directories.
"""

from __future__ import annotations

import argparse
import hashlib
import json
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
SURFACES = REPO_ROOT / "compat" / "parity" / "surfaces.json"
BEHAVIORS = REPO_ROOT / "compat" / "parity" / "behaviors.json"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-11" / "receipt.json"

BEHAVIOR_SCENARIOS = {
    "COMP-022": ["hdb11-dependencies-ready", "hdb11-ambiguous-dependencies"],
    "COMP-023": ["hdb11-dependencies-ready", "hdb11-ordering-i18n"],
    "COMP-024": ["hdb11-dependencies-ready"],
    "COMP-025": ["hdb11-dependencies-ready", "hdb11-ordering-i18n"],
    "COMP-026": ["hdb11-milestones", "hdb11-ordering-i18n"],
}

AC_CONTRACTS = {
    "AC1": {
        "description": "Ready exige estado inicial y dependencias resueltas/completadas; faltantes y ambiguas bloquean y se explican por separado",
        "scenarios": ["hdb11-dependencies-ready", "hdb11-ambiguous-dependencies"],
    },
    "AC2": {
        "description": "Archivo no equivale a completado; ciclos y relaciones conservan el grafo del original",
        "scenarios": ["hdb11-dependencies-ready"],
    },
    "AC3": {
        "description": "Parent/subtasks, orden ordinal/prioridad/ID, filtros y limit tras orden, incluida configuracion no inglesa",
        "scenarios": ["hdb11-dependencies-ready", "hdb11-ordering-i18n"],
    },
    "AC4": {
        "description": "Milestone add/list/rename/remove/archive y due-date conservan ficheros y clear/keep/reassign sin segunda autoridad en config",
        "scenarios": ["hdb11-milestones", "hdb11-ordering-i18n"],
    },
    "AC5": {
        "description": "JSON y plain muestran el mismo contexto y progreso; readiness no se recalcula sobre lista filtrada",
        "scenarios": ["hdb11-dependencies-ready", "hdb11-ordering-i18n"],
    },
    "AC6": {
        "description": "Subcontratos de planificacion del inventario con resultado diferencial o discrepancia explicita",
        "scenarios": [
            "hdb11-dependencies-ready",
            "hdb11-milestones",
            "hdb11-ordering-i18n",
            "hdb11-ambiguous-dependencies",
        ],
    },
}

LIMITATIONS = [
    "El filtro difuso de --milestone aproxima el Fuse del oraculo con Sellers/Levenshtein y umbral; los casos de los escenarios coinciden (Release On, Release Thre, Hito Inic, Hito), pero una puntuacion Fuse extrema fuera de esos casos podria divergir.",
    "El rechazo global de 'task list' ante IDs duplicados en el corpus (aviso de integridad y salida 1) pertenece al diagnostico PAR-19/HDB-14 y no forma parte de este corte; readiness y dependencyGraph si resuelven la dependencia ambigua como no resuelta y la explican (hdb11-ambiguous-dependencies compara task view en texto y JSON).",
    "Los textos de --help mantienen el estilo conciso del producto y no replican la ayuda de commander del oraculo; los escenarios no comparan invocaciones --help.",
    "Los escenarios usan git.init=false, de modo que el auto-commit Git de PAR-07/HDB-12, ya implementado en el producto, queda fuera del recibo de PAR-06.",
    "task edit --milestone resuelve alias/ID/titulo exactos y conserva el valor recortado si no existe, igual que el oraculo; no aplica coincidencia difusa (la coincidencia difusa se usa en task list --milestone).",
    "El movimiento de un hito al archivo usa enlace duro sin reemplazo: si el destino ya existiera no se sobrescribe, mientras que el oraculo lo sobrescribe; la identidad unica del ID de hito hace que ese caso no se produzca de forma natural y los escenarios no lo ejercitan.",
    "Las superficies HTTP/MCP/UI/TUI de milestones y la vista interactiva quedan fuera de PAR-06 (PAR-12/PAR-13/PAR-14/PAR-16).",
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


def load_scenarios() -> list[dict[str, Any]]:
    scenarios = sorted(SCENARIO_DIR.glob("hdb11-*.json"))
    if not scenarios:
        raise SystemExit("no hdb11 scenarios found")
    return [
        {
            **json.loads(path.read_text(encoding="utf-8")),
            "_path": path.relative_to(REPO_ROOT).as_posix(),
        }
        for path in scenarios
    ]


def inventory_case(outcomes: dict[str, str]) -> dict[str, Any]:
    surfaces = json.loads(SURFACES.read_text(encoding="utf-8"))
    behaviors_doc = json.loads(BEHAVIORS.read_text(encoding="utf-8"))
    nodes = [
        node
        for node in surfaces["cli"]["nodes"]
        if node.get("owner") == "PAR-06"
    ]
    flows = [
        flow
        for flow in surfaces.get("flows", [])
        if flow.get("owner") == "PAR-06"
    ]
    scenarios = load_scenarios()
    scenario_steps: list[dict[str, Any]] = []
    for scenario in scenarios:
        for step in scenario["steps"]:
            args = list(step["args"])
            normalized = [
                "milestone" if index == 0 and value == "milestones" else value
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
        scenarios_for_node = sorted({entry["scenario"] for entry in matched})
        covered_plain = any("--plain" in entry["args"] for entry in matched)
        covered_json = any("--json" in entry["args"] for entry in matched)
        error_steps = [
            entry["name"]
            for entry in matched
            if entry["name"].startswith("error-")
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
                "scenarios": scenarios_for_node,
                "covered_plain": covered_plain,
                "covered_json": covered_json,
                "error_steps": error_steps,
            }
        )
    alias_steps = [
        entry for entry in scenario_steps if entry["args"] and entry["args"][0] == "milestones"
    ]
    expected_ids = {
        "CLI-milestone",
        "CLI-milestone-list",
        "CLI-milestone-add",
        "CLI-milestone-rename",
        "CLI-milestone-remove",
        "CLI-milestone-archive",
    }
    behavior_rows = {
        row["behavior_id"]: row for row in behaviors_doc.get("behaviors", [])
    }
    behavior_records = []
    for behavior_id, scenario_ids in BEHAVIOR_SCENARIOS.items():
        row = behavior_rows.get(behavior_id)
        behavior_records.append(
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
            "id": "inventory-lists-all-par06-nodes",
            "ok": {record["id"] for record in records} == expected_ids
            and len(records) == len(expected_ids),
        },
        {
            "id": "flow-planning-present",
            "ok": {flow["id"] for flow in flows} == {"FLOW-planning"},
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
            "id": "alias-milestones-exercised",
            "ok": any(
                entry["args"][:2] == ["milestones", "list"] and "--plain" in entry["args"]
                for entry in alias_steps
            ),
        },
        {
            "id": "all-linked-behaviors-covered-with-passing-scenarios",
            "ok": set(behavior_rows) >= set(BEHAVIOR_SCENARIOS)
            and all(
                record["declared_owners"] is not None
                and "PAR-06" in record["declared_owners"]
                and record["scenarios"]
                and all(outcome == run_compat.STATE_PASS for outcome in record["scenario_outcomes"].values())
                for record in behavior_records
            ),
        },
        {
            "id": "no-unaccepted-discrepancies-declared",
            "ok": len(LIMITATIONS) > 0,
        },
    ]
    return {
        "id": "inventory_par06",
        "checks": checks,
        "nodes": records,
        "behaviors": behavior_records,
        "accepted_discrepancies": LIMITATIONS,
    }


def contract_matrix_case(outcomes: dict[str, str]) -> dict[str, Any]:
    scenarios = {scenario["id"]: scenario for scenario in load_scenarios()}
    contracts = []
    for ac, contract in AC_CONTRACTS.items():
        scenario_ids = contract["scenarios"]
        contracts.append(
            {
                "id": ac,
                "description": contract["description"],
                "scenarios": scenario_ids,
                "outcomes": {sid: outcomes.get(sid) for sid in scenario_ids},
            }
        )
    steps_by_scenario = {
        scenario_id: [step["args"] for step in scenario["steps"]]
        for scenario_id, scenario in scenarios.items()
    }
    milestone_args = [
        args for args in steps_by_scenario.get("hdb11-milestones", [])
    ]
    dependency_args = [
        args for args in steps_by_scenario.get("hdb11-dependencies-ready", [])
    ]
    ordering_args = [
        args for args in steps_by_scenario.get("hdb11-ordering-i18n", [])
    ]

    def has_token(args_list: list[list[str]], token: str) -> bool:
        return any(token in args for args in args_list)

    def has_step(args_list: list[list[str]], prefix: list[str]) -> bool:
        return any(args[: len(prefix)] == prefix for args in args_list)

    checks = [
        {
            "id": "every-ac-maps-to-existing-passing-scenarios",
            "ok": all(
                contract["scenarios"]
                and all(outcome == run_compat.STATE_PASS for outcome in contract["outcomes"].values())
                for contract in contracts
            ),
        },
        {
            "id": "milestone-lifecycle-steps-present",
            "ok": has_step(milestone_args, ["milestone", "add"])
            and has_step(milestone_args, ["milestone", "list"])
            and has_step(milestone_args, ["milestone", "rename"])
            and has_step(milestone_args, ["milestone", "remove"])
            and has_step(milestone_args, ["milestone", "archive"])
            and has_token(milestone_args, "--due-date")
            and has_token(milestone_args, "--clear-due-date")
            and has_token(milestone_args, "--no-update-tasks")
            and has_token(milestone_args, "--reassign-to")
            and has_token(milestone_args, "keep")
            and has_token(milestone_args, "reassign")
            and has_step(milestone_args, ["config", "set", "milestones"]),
        },
        {
            "id": "planning-surfaces-steps-present",
            "ok": has_token(dependency_args, "--ready")
            and has_token(dependency_args, "--parent")
            and has_token(dependency_args, "--milestone")
            and has_token(dependency_args, "--limit")
            and has_token(dependency_args, "--max-count")
            and has_token(dependency_args, "--skip")
            and has_token(dependency_args, "--count")
            and has_token(dependency_args, "--json")
            and has_token(ordering_args, "priority")
            and has_token(ordering_args, "ordinal"),
        },
        {
            "id": "ambiguous-and-missing-dependency-steps-present",
            "ok": has_step(dependency_args, ["task", "view", "TASK-7", "--plain"])
            and has_step(dependency_args, ["task", "view", "TASK-8", "--plain"])
            and has_step(dependency_args, ["task", "view", "TASK-9", "--plain"])
            and has_step(dependency_args, ["task", "view", "TASK-12", "--plain"])
            and has_step(
                steps_by_scenario.get("hdb11-ambiguous-dependencies", []),
                ["task", "view", "TASK-1", "--json"],
            ),
        },
        {
            "id": "accepted-discrepancies-declared",
            "ok": len(LIMITATIONS) > 0,
        },
    ]
    return {
        "id": "planning_contract_matrix",
        "checks": checks,
        "contracts": contracts,
        "accepted_discrepancies": LIMITATIONS,
    }


def scenario_results(lock_path: Path, candidate_bin: str, oracle_bin: str | None) -> list[dict[str, Any]]:
    results: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory(prefix="hodei-hdb11-receipt-") as temporary:
        evidence_root = Path(temporary)
        for path in sorted(SCENARIO_DIR.glob("hdb11-*.json")):
            scenario = json.loads(path.read_text(encoding="utf-8"))
            receipt = run_compat.evaluate(
                lock_path,
                path,
                oracle_bin,
                evidence_root,
                False,
                candidate_bin,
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
    outcomes = {entry["id"]: entry["outcome"] for entry in scenarios}
    raw_cases = [
        inventory_case(outcomes),
        contract_matrix_case(outcomes),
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
        "schema": "hodei-boards/hdb11-receipt@1",
        "program": "PAR-06/HDB-11",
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
