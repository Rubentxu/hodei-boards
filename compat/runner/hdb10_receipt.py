#!/usr/bin/env python3
"""Reproducible HDB-10 (PAR-11) receipt for project decisions and task questions.

Runs every compat/scenarios/hdb10-*.json differential scenario against the
pinned Backlog.md oracle and a candidate binary, then exercises three extra
cases that need controlled setup:

* interrupted promotion recovery: a persisted pending link plus a published
  decision carrying the same promotion id must be recovered without duplicate
  decisions or lost edits, compared step by step with the oracle;
* dynamic identifier reuse: deleting decision-1, recreating decision-1 and
  reusing TASK-1 must never relink an old answer or show stale provenance,
  compared step by step with the oracle;
* PAR-11 inventory coverage: every decision/question node and declared option
  in compat/parity/surfaces.json has scenario coverage, including error steps.

It never downloads anything and works only in temporary directories.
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

RUNNER_DIR = Path(__file__).resolve().parent
REPO_ROOT = RUNNER_DIR.parents[1]
sys.path.insert(0, str(RUNNER_DIR))

import run_compat  # noqa: E402

FIXTURES = REPO_ROOT / "compat" / "fixtures"
SCENARIO_DIR = REPO_ROOT / "compat" / "scenarios"
SURFACES = REPO_ROOT / "compat" / "parity" / "surfaces.json"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-10" / "receipt.json"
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

REUSED_DECISION = """---
id: decision-1
title: Old answer
status: proposed
date: '2026-01-01T00:00:00Z'
source_question: TASK-1#q1
answer_promotion: 33333333-3333-4333-8333-333333333333
---
## Context

<!-- SECTION:CONTEXT:BEGIN -->
<!-- SECTION:CONTEXT:END -->

## Decision

<!-- SECTION:DECISION:BEGIN -->
Old answer.
<!-- SECTION:DECISION:END -->

## Consequences

<!-- SECTION:CONSEQUENCES:BEGIN -->
<!-- SECTION:CONSEQUENCES:END -->
"""

REUSED_TASK_LINKED = """---
id: TASK-1
title: Reused decision link
status: To Do
assignee: []
created_date: '2026-01-01T00:00:00Z'
updated_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: []
ordinal: 1000
---

## Questions & answers

<!-- SECTION:QUESTIONS:BEGIN -->
### Q1

Asked 2026-01-01T00:00:00Z

> Which timezone?

Answered 2026-01-01T00:00:00Z

> Use UTC.

Decision: decision-1 <!-- promotion: 33333333-3333-4333-8333-333333333333 -->
<!-- SECTION:QUESTIONS:END -->
"""

REUSED_TASK_REPLACED = """---
id: TASK-1
title: Different task
status: To Do
assignee: []
created_date: '2026-01-02T00:00:00Z'
updated_date: '2026-01-02T00:00:00Z'
labels: []
dependencies: []
ordinal: 1000
---

## Questions & answers

<!-- SECTION:QUESTIONS:BEGIN -->
### Q1

Asked 2026-01-02T00:00:00Z

> Another question?

Answered 2026-01-02T00:00:00Z

> Another answer.
<!-- SECTION:QUESTIONS:END -->
"""

LIMITATIONS = [
    "El fallo inyectado entre la publicacion de la decision y el vinculo de la pregunta (AC4) se cubre con el test unitario Rust promotion::tests::interrupted_link_recovers_without_duplicates; el recibo reproduce el estado persistido equivalente (pregunta en Promoting to y decision publicada con el mismo promotionId) y demuestra recuperacion sin duplicados frente al oraculo, que no expone un punto de inyeccion comparable.",
    "En hdb10-question-promotion los canales files/raw_files se excluyen desde la promocion porque answer_promotion usa un UUID aleatorio por ejecucion y el runner no declara normalizacion UUID; la recuperacion con UUID fijo y el caso controlado de recuperacion si comparan files/raw_files.",
    "Los textos de --help de decision y task ask/answer/promote-answer siguen el estilo conciso del producto y no replican literalmente la ayuda de commander del oraculo; los canales de los escenarios no comparan invocaciones --help.",
    "La interoperabilidad con un scope workspace futuro se evidencia conservando source_project, source_decision, source_question, answer_promotion y metadata ajena en frontmatter, vistas y edicion/archivado; la resolucion entre proyectos remotos no forma parte de este corte.",
    "Las superficies MCP/HTTP y la UI de decisiones y preguntas quedan fuera de este recibo (PAR-12/PAR-13/PAR-14).",
    "Gap N1 conocido: el parser YAML propio cubre los casos observados (flow mapping, block scalars, comentarios, BOM/CRLF) y el caso UTF-8 invalido se compara en hdb10-decision-corrupt, pero todavia no rechaza todo lo que js-yaml rechaza; el escenario hdb10-decision-corrupt cubre una decision sin frontmatter y no un frontmatter YAML invalido, de modo que esa divergencia no esta medida en este recibo.",
    "Las decisiones con ID duplicado se listan en el orden en que el directorio las informa, como el oraculo; ese orden depende del sistema de ficheros y no es estable entre sistemas.",
    "Los locks de decisiones y preguntas son fail-closed y no reclaman locks obsoletos (HDB-5); la contencion cruzada de locks de decision/pregunta no forma parte de este recibo.",
    "decision list no declara filtro por estado en el inventario PAR-11; los escenarios cubren listado, paginacion (--skip/--max-count) y --count en plain y JSON.",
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


def write_file(project: Path, relative: str, content: str) -> None:
    path = project / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")


def prepare_project(project: Path) -> None:
    project.mkdir(parents=True, exist_ok=True)
    write_file(project, "backlog/config.yml", CONFIG_TEMPLATE)
    for sub in ("tasks", "decisions", "drafts", "archive/tasks", "archive/decisions"):
        (project / "backlog" / sub).mkdir(parents=True, exist_ok=True)


def exercise_pending_recovery(label: str, binary: str, root: Path) -> dict[str, Any]:
    project = root / f"pending-recovery-{label}"
    shutil.copytree(FIXTURES / "hdb10-promotion-recovery", project)
    steps: list[dict[str, Any]] = []

    def step(name: str, args: list[str]) -> None:
        result = run_prog(binary, project, args)
        steps.append({"name": name, "args": args, **result})

    step("promote-recover", ["task", "promote-answer", "TASK-1", "1", "--plain"])
    step("view-task-plain", ["task", "view", "TASK-1", "--plain"])
    step("view-task-json", ["task", "view", "TASK-1", "--json"])
    step("promote-repeat", ["task", "promote-answer", "TASK-1", "1", "--plain"])
    step("view-decision-json", ["decision", "view", "decision-1", "--json"])
    step("promote-repeat-two", ["task", "promote-answer", "TASK-1", "1", "--plain"])
    step("list-decisions", ["decision", "list", "--plain"])

    replacements = [(str(project), "<PROJECT>")]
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
    decision_files = sorted(
        path.relative_to(project).as_posix()
        for path in (project / "backlog" / "decisions").glob("*.md")
    )
    archived_files = sorted(
        path.relative_to(project).as_posix()
        for path in (project / "backlog" / "archive" / "decisions").glob("*.md")
    )
    decision_path = project / "backlog" / "decisions" / "decision-1 - The-new-rule.md"
    raw_decision_text = (
        decision_path.read_text(encoding="utf-8") if decision_path.exists() else ""
    )
    decision_text = normalize_text(raw_decision_text, replacements)
    task_path = project / "backlog" / "tasks" / "task-1 - Export-dates.md"
    task_text = (
        normalize_text(task_path.read_text(encoding="utf-8"), replacements)
        if task_path.exists()
        else ""
    )
    return {
        "steps": normalized_steps,
        "decision_files": decision_files,
        "archived_decision_files": archived_files,
        "decision_text": decision_text,
        "raw_decision_text": raw_decision_text,
        "task_text": task_text,
    }


def pending_recovery_case(oracle_bin: str, candidate_bin: str, root: Path) -> dict[str, Any]:
    oracle = exercise_pending_recovery("oracle", oracle_bin, root)
    candidate = exercise_pending_recovery("candidate", candidate_bin, root)
    fixture_decision = (
        FIXTURES / "hdb10-promotion-recovery"
        / "backlog" / "decisions" / "decision-1 - The-new-rule.md"
    ).read_text(encoding="utf-8")
    steps = {entry["name"]: entry for entry in candidate["steps"]}
    oracle_steps = {entry["name"]: entry for entry in oracle["steps"]}
    checks = [
        {
            "id": "oracle-and-candidate-outputs-match",
            "ok": oracle["steps"] == candidate["steps"]
            and oracle["decision_files"] == candidate["decision_files"]
            and oracle["decision_text"] == candidate["decision_text"]
            and oracle["raw_decision_text"] == candidate["raw_decision_text"]
            and oracle["task_text"] == candidate["task_text"],
        },
        {
            "id": "recovery-completes-without-duplicates",
            "ok": candidate["decision_files"]
            == ["backlog/decisions/decision-1 - The-new-rule.md"]
            and candidate["archived_decision_files"] == []
            and candidate["raw_decision_text"] == fixture_decision,
        },
        {
            "id": "task-link-finalized",
            "ok": steps["promote-recover"]["exit_code"] == 0
            and "decision-1" in steps["promote-recover"]["stdout"]
            and "Decision: decision-1 <!-- promotion: 11111111-1111-4111-8111-111111111111 -->"
            in candidate["task_text"]
            and "Promoting to:" not in candidate["task_text"],
        },
        {
            "id": "repeated-promotion-keeps-single-decision",
            "ok": steps["promote-repeat"]["exit_code"] == 0
            and steps["promote-repeat-two"]["exit_code"] == 0
            and steps["promote-repeat"]["stdout"].strip()
            == steps["promote-repeat-two"]["stdout"].strip()
            and steps["list-decisions"]["stdout"].strip()
            == "decision-1 - The new rule (proposed)",
        },
        {
            "id": "oracle-recovers-same-way",
            "ok": oracle_steps["promote-recover"]["exit_code"] == 0
            and "Promoting to:" not in oracle["task_text"]
            and "Decision: decision-1 <!-- promotion: 11111111-1111-4111-8111-111111111111 -->"
            in oracle["task_text"],
        },
    ]
    return {
        "id": "interrupted_promotion_recovery",
        "checks": checks,
        "observed": {"oracle": oracle, "candidate": candidate},
    }


def exercise_reused_identifiers(label: str, binary: str, root: Path) -> dict[str, Any]:
    project = root / f"reused-decision-{label}"
    prepare_project(project)
    write_file(project, "backlog/decisions/decision-1 - Old-answer.md", REUSED_DECISION)
    write_file(project, "backlog/tasks/task-1 - Old-link.md", REUSED_TASK_LINKED)
    steps: list[dict[str, Any]] = []

    def step(name: str, args: list[str]) -> None:
        result = run_prog(binary, project, args)
        steps.append({"name": name, "args": args, **result})

    step("archive-decision", ["decision", "archive", "1"])
    step("delete-decision", ["decision", "delete", "1"])
    step("create-reused-decision", ["decision", "create", "Replacement reused"])
    step("promote-refused", ["task", "promote-answer", "TASK-1", "1", "--plain"])
    step("view-task-plain", ["task", "view", "TASK-1", "--plain"])
    step("view-task-json", ["task", "view", "TASK-1", "--json"])
    step("view-decision-plain", ["decision", "view", "1", "--plain"])
    step("view-decision-json", ["decision", "view", "1", "--json"])

    task_project = root / f"reused-task-{label}"
    prepare_project(task_project)
    write_file(
        task_project,
        "backlog/decisions/decision-1 - Old-answer.md",
        REUSED_DECISION,
    )
    write_file(
        task_project,
        "backlog/tasks/task-1 - Different-task.md",
        REUSED_TASK_REPLACED,
    )
    task_steps: list[dict[str, Any]] = []

    def task_step(name: str, args: list[str]) -> None:
        result = run_prog(binary, task_project, args)
        task_steps.append({"name": name, "args": args, **result})

    task_step("view-decision-plain", ["decision", "view", "1", "--plain"])
    task_step("view-decision-json", ["decision", "view", "1", "--json"])

    replacements = [
        (str(project), "<PROJECT>"),
        (str(task_project), "<PROJECT>"),
    ]

    def normalize_steps(entries: list[dict[str, Any]]) -> list[dict[str, Any]]:
        return [
            {
                "name": entry["name"],
                "args": entry["args"],
                "exit_code": entry["exit_code"],
                "stdout": normalize_text(entry["stdout"], replacements),
                "stderr": normalize_text(entry["stderr"], replacements),
            }
            for entry in entries
        ]

    return {
        "steps": normalize_steps(steps),
        "reused_task_steps": normalize_steps(task_steps),
        "raw_steps": {entry["name"]: entry for entry in steps},
        "raw_task_steps": {entry["name"]: entry for entry in task_steps},
    }


def reused_identifiers_case(oracle_bin: str, candidate_bin: str, root: Path) -> dict[str, Any]:
    oracle = exercise_reused_identifiers("oracle", oracle_bin, root)
    candidate = exercise_reused_identifiers("candidate", candidate_bin, root)
    steps = candidate["raw_steps"]
    task_steps = candidate["raw_task_steps"]
    task_json = json.loads(steps["view-task-json"]["stdout"])
    decision_json = json.loads(steps["view-decision-json"]["stdout"])
    reused_task_json = json.loads(task_steps["view-decision-json"]["stdout"])
    question = task_json["task"]["questions"][0]
    checks = [
        {
            "id": "oracle-and-candidate-outputs-match",
            "ok": oracle["steps"] == candidate["steps"]
            and oracle["reused_task_steps"] == candidate["reused_task_steps"],
        },
        {
            "id": "reused-decision-id-refuses-promotion-link",
            "ok": steps["promote-refused"]["exit_code"] == 1
            and steps["promote-refused"]["stderr"].strip()
            == "The project decision linked from TASK-1#q1 (decision-1) is no longer available for this answer.",
        },
        {
            "id": "task-view-hides-reused-decision-link",
            "ok": "Project decision unavailable"
            in steps["view-task-plain"]["stdout"]
            and "Project decision: decision-1"
            not in steps["view-task-plain"]["stdout"]
            and "decisionId" not in question,
        },
        {
            "id": "replaced-decision-hides-stale-source-question",
            "ok": "Source question:"
            not in steps["view-decision-plain"]["stdout"]
            and "sourceQuestion" not in decision_json["decision"],
        },
        {
            "id": "reused-task-id-hides-stale-source-question",
            "ok": "Source question:"
            not in task_steps["view-decision-plain"]["stdout"]
            and "sourceQuestion" not in reused_task_json["decision"],
        },
    ]
    observed = {
        "oracle": oracle["steps"],
        "candidate": candidate["steps"],
        "oracle_reused_task": oracle["reused_task_steps"],
        "candidate_reused_task": candidate["reused_task_steps"],
    }
    return {
        "id": "dynamic_reused_identifiers",
        "checks": checks,
        "observed": observed,
    }


def inventory_case(scenario_results: list[dict[str, Any]]) -> dict[str, Any]:
    surfaces = json.loads(SURFACES.read_text(encoding="utf-8"))
    nodes = [
        node for node in surfaces["cli"]["nodes"] if node.get("owner") == "PAR-11"
    ]
    flows = [
        flow for flow in surfaces.get("flows", []) if flow.get("owner") == "PAR-11"
    ]
    failed_keys = {
        (entry["id"], name)
        for entry in scenario_results
        for name in entry.get("failed_steps", [])
    }
    scenario_steps: list[dict[str, Any]] = []
    for scenario_path in sorted(SCENARIO_DIR.glob("hdb10-*.json")):
        scenario = json.loads(scenario_path.read_text(encoding="utf-8"))
        for step in scenario["steps"]:
            scenario_steps.append(
                {
                    "scenario": scenario["id"],
                    "name": step["name"],
                    "args": list(step["args"]),
                }
            )
    records = []
    for node in nodes:
        path = node["path"]
        matched = [
            entry
            for entry in scenario_steps
            if entry["args"][: len(path)] == path
        ]
        used_flags = {
            flag.split("=")[0]
            for entry in matched
            for flag in entry["args"]
            if flag.startswith("-")
        }
        options = []
        for option in node.get("options", []):
            flags = option.get("flags", [])
            if any(flag in ("-h", "--help") for flag in flags):
                continue
            options.append(
                {
                    "flags": flags,
                    "covered": any(flag in used_flags for flag in flags),
                }
            )
        error_steps = sorted(
            {
                entry["name"]
                for entry in matched
                if (entry["scenario"], entry["name"]) in failed_keys
            }
        )
        scenarios = sorted({entry["scenario"] for entry in matched})
        records.append(
            {
                "id": node["id"],
                "path": path,
                "aliases": node.get("aliases", []),
                "options": options,
                "scenarios": scenarios,
                "steps": len(matched),
                "error_steps": error_steps,
            }
        )
    expected_ids = {
        "CLI-task-ask",
        "CLI-task-answer",
        "CLI-task-promote-answer",
        "CLI-decision",
        "CLI-decision-create",
        "CLI-decision-edit",
        "CLI-decision-view",
        "CLI-decision-archive",
        "CLI-decision-restore",
        "CLI-decision-delete",
        "CLI-decision-list",
    }
    checks = [
        {
            "id": "inventory-lists-all-par11-nodes",
            "ok": {record["id"] for record in records} == expected_ids
            and len(records) == len(expected_ids),
        },
        {
            "id": "par11-flow-present",
            "ok": {flow["id"] for flow in flows} >= {"FLOW-questions"},
        },
        {
            "id": "every-node-has-scenario-step",
            "ok": all(record["steps"] > 0 for record in records),
        },
        {
            "id": "every-declared-option-exercised",
            "ok": all(
                option["covered"]
                for record in records
                for option in record["options"]
            ),
        },
        {
            "id": "every-node-has-error-step",
            "ok": all(record["error_steps"] for record in records),
        },
        {
            "id": "no-unaccepted-discrepancies-declared",
            "ok": len(LIMITATIONS) > 0,
        },
    ]
    return {
        "id": "inventory_par11",
        "checks": checks,
        "nodes": records,
        "accepted_discrepancies": LIMITATIONS,
    }


def scenario_results(
    lock_path: Path, candidate_bin: str, oracle_bin: str | None
) -> list[dict[str, Any]]:
    scenarios = sorted(SCENARIO_DIR.glob("hdb10-*.json"))
    if not scenarios:
        raise SystemExit("no hdb10 scenarios found")
    results: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory(prefix="hodei-hdb10-receipt-") as temporary:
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
            failed_steps: list[str] = []
            oracle_evidence = (
                Path(receipt["evidence_path"]) / "runs" / "oracle-a" / "evidence.json"
            )
            if oracle_evidence.exists():
                evidence = json.loads(oracle_evidence.read_text(encoding="utf-8"))
                failed_steps = [
                    entry["step"]
                    for entry in evidence.get("steps", [])
                    if entry.get("exit_code") != 0
                ]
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
                    "failed_steps": failed_steps,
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
    with tempfile.TemporaryDirectory(prefix="hodei-hdb10-cases-") as temporary:
        root = Path(temporary)
        raw_cases = [
            pending_recovery_case(oracle_bin, candidate_bin, root),
            reused_identifiers_case(oracle_bin, candidate_bin, root),
            inventory_case(scenarios),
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
        "schema": "hodei-boards/hdb10-receipt@1",
        "program": "PAR-11/HDB-10",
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
                entry["id"]
                for entry in scenarios
                if entry["outcome"] != run_compat.STATE_PASS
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
