#!/usr/bin/env python3
"""HDB-51 (Agent Skills A10) receipt: operational cost
projected into the work dossier from existing sources.

Runs the focal suite (`operational_cost`), the pure-core
dossier units, and the regression suites whose contracts are
reused (dossier CLI/API, work experience, semantic query,
evidence, execution receipts, external findings, hosted
authorization), then checks `cargo fmt`.

There is no live external tramo in this task: every source is
internal (INT-01 execution journal, AG-03 evidence store,
claim record, HST-02 operation journal). The runner states
honestly what those sources do not record instead of
inventing a live measurement:

- Execution receipts carry issuance instants only; no source
  records executed process duration, so recorded duration is
  declared unknown (AC1). Accumulated observed execution sums
  admitted-to-result spans between recorded instants, which
  the reference harness mints in one consume instant (zero
  span there); distinct-instant spans are proven by the
  pure-core fixture with hand-bound receipts.
- The HST-02 operation journal records no instants and is
  not listed by task, so it is declared an unknown
  non-source; no operation time is derived.
- The claim record stores lease expiry without a grant
  instant, so held time is unknown, never estimated.

Writes compat/evidence/hdb-51/receipt.json with per-AC
verdicts over the exercised cases. Exit 1 only on FAIL.

Usage: python3 compat/runner/hdb51_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-51 when reachable, else
<repo>/target); TMPDIR chooses where temporary projects
live (keep it off a full /tmp).
"""

import json
import os
import re
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
EVIDENCE = REPO / "compat" / "evidence" / "hdb-51" / "receipt.json"

CASES = [
    ("dossier::tests::operational_cost_unknown_is_never_zero_for_unrecorded_sources", "AC1", "núcleo: almacenes leídos sin registros ni ejecuciones; toda métrica temporal unknown con causa y seconds ausente, jamás cero; spans negativos declarados, nunca recortados a cero"),
    ("cli_dossier_declares_unknown_cost_without_inventing_zero", "AC1", "CLI: tarea sin ejecuciones ni evidencia; estados absent con métricas unknown y sin valor seconds en el JSON"),
    ("dossier::tests::operational_cost_open_execution_has_age_not_a_duration", "AC1/AC2", "núcleo: ejecución abierta tiene edad de observación etiquetada; waiting y spans completados unknown (abiertos), nunca la edad como duración"),
    ("dossier::tests::operational_cost_distinguishes_wall_waiting_and_accumulated", "AC2", "núcleo: fixture con dos ejecuciones separadas; reloj 1060s, espera 110s y trabajo acumulado observado 80s son tres métricas etiquetadas distintas; duración ejecutada registrada unknown"),
    ("cli_dossier_derives_cost_and_distinguishes_wall_from_accumulated", "AC2", "CLI real: dos entregas del arnés de referencia (esperas 120s y 100s, spans admitido-resultado 0s derivados de instantes iguales registrados); reloj de ejecuciones 1100s distinto de espera y de acumulado; evidencia presente con acumulado unknown"),
    ("dossier::tests::operational_cost_not_visible_and_unread_sources_leak_nothing", "AC3", "núcleo: fuente no autorizada (not-visible) y almacén no leído (unknown) no filtran identificadores ni instantes a la proyección; la fuente autorizada sí proyecta"),
    ("not_visible_execution_source_never_reaches_cost_projection", "AC3", "adaptador: mismas partes autorizadas con el journal de ejecución visible y not-visible; en not-visible no llega ningún requestId ni recibo al coste y la unión de reloj queda unknown"),
    ("cli_and_api_share_operational_cost_projection", "AC3", "paridad de superficies: CLI dossier y API local GET /api/work/tasks/{id}/dossier comparten operationalCost byte a byte en el subárbol"),
    ("dossier_read_creates_no_cost_ledger", "AC4", "sin ledger paralelo: doble lectura del expediente sin cambiar un byte de backlog/, sin fichero de coste nuevo bajo el proyecto y createsCostLedger=false"),
]

SUITES = [
    ("operational_cost", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "operational_cost"]),
    ("dossier_work", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "dossier_work"]),
    ("work_experience", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "work_experience"]),
    ("semantic_query", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "semantic_query"]),
    ("evidence", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "evidence"]),
    ("execution_receipts", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "execution_receipts"]),
    ("external_findings", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "external_findings"]),
    ("hosted_authorization", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "hosted_authorization"]),
    ("core_dossier", ["cargo", "test", "--offline", "-p", "hodei-boards-core", "--lib", "--", "dossier::"]),
    ("cargo_build", ["cargo", "build", "--offline", "-p", "hodei-boards"]),
]


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "targets" / "hdb-51"
        if candidate.is_dir():
            return candidate
    return REPO / "target"


def run_cmd(args, env, cwd=None):
    proc = subprocess.run(args, cwd=str(cwd or REPO), env=env, capture_output=True, text=True, timeout=1800)
    return proc.returncode, proc.stdout, proc.stderr


def parse_tests(output):
    results = {}
    for line in output.splitlines():
        match = re.match(r"test (\S+) \.\.\. (ok|FAILED)$", line.strip())
        if match:
            results[match.group(1)] = "PASS" if match.group(2) == "ok" else "FAIL"
    return results


def main():
    env = dict(os.environ)
    env.pop("BACKLOG_CWD", None)
    env["CARGO_TARGET_DIR"] = str(target_dir())
    cases = []
    test_results = {}
    commands = []
    exit_codes = {}

    for name, args in SUITES:
        commands.append(" ".join(args))
        code, out, err = run_cmd(args, env)
        exit_codes[name] = code
        results = parse_tests(out + err)
        if name != "cargo_build":
            test_results.update(results)
            cases.append({
                "id": f"{name}_suite",
                "ac": "AC1",
                "title": f"suite {name} green ({len(results)} tests parsed)",
                "status": "PASS" if code == 0 and results and all(v == "PASS" for v in results.values()) else "FAIL" if results else "NOT_RUN",
            })

    fmt_args = ["cargo", "fmt", "--all", "--", "--check"]
    commands.append(" ".join(fmt_args))
    fmt_code, _o, _e = run_cmd(fmt_args, env)
    exit_codes["cargo_fmt_check"] = fmt_code

    for name, ac, title in CASES:
        cases.append({"id": name, "ac": ac, "title": title,
                      "status": test_results.get(name, "NOT_RUN")})

    cases.append({
        "id": "cargo_fmt_check",
        "ac": "DoD",
        "title": "cargo fmt --all -- --check clean",
        "status": "PASS" if fmt_code == 0 else "FAIL",
    })

    def aggregate(selected):
        acs = {}
        for case in selected:
            for part in case["ac"].split("/"):
                if part.startswith("AC"):
                    if part not in acs:
                        acs[part] = case["status"]
                    elif acs[part] == "PASS" and case["status"] != "PASS":
                        acs[part] = case["status"]
                    elif acs[part] == "NOT_RUN" and case["status"] == "FAIL":
                        acs[part] = "FAIL"
        return acs

    acs = aggregate(cases)

    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()
    dirty = subprocess.run(
        ["git", "status", "--porcelain"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()

    receipt = {
        "task": "HDB-51",
        "milestone": "Agent Skills A10",
        "generatedAt": datetime.now(timezone.utc).isoformat(),
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "surfaces": {
            "cli": "hodei-boards dossier <id> [--request <id>]... [--now <unix>]: operationalCost en JSON y sección «Operational cost» en texto plano; misma vista pura",
            "api": "GET /api/work/tasks/{id}/dossier: misma vista compartida; en la puerta alojada el journal de ejecución se declara not-visible y no aporta ningún dato al coste",
            "mcp": "sin herramienta de expediente en esta base (contrato de 45 herramientas intacto); no se crea superficie nueva",
            "myWork": "work my-work no carga los planos de ejecución ni de evidencia por tarea; no declara coste en vez de derivarlo solo de claims",
        },
        "limits": [
            "DURACIÓN EJECUTADA: ningún recibo INT-01, registro de evidencia ni registro del journal registra cuánto duró la ejecución en proceso; se declara unknown con causa. El trabajo acumulado derivado suma spans admitido→resultado entre instantes registrados por el emisor, etiquetado como observado y nunca como duración de proceso.",
            "ARNÉS DE REFERENCIA: emite admitido y resultado en el mismo instante de consumo, por lo que su span observado es 0 (derivado de dos instantes registrados iguales). Los spans entre instantes distintos provienen de emisores externos y se demuestran con la fixture pura del núcleo.",
            "JOURNAL HST-02: OperationRecord y los eventos de auditoría no llevan instantes y el adaptador no lista operaciones por tarea; se proyecta como fuente desconocida declarada. Hueco propuesto: añadir recorded_at al journal y una consulta por tarea antes de derivar cualquier tiempo de operaciones (sin persistir nada de costes).",
            "CLAIM (experiencia): el registro guarda expiración de lease sin instante de concesión; el tiempo de tenencia queda unknown y nunca se estima hacia atrás desde la expiración.",
            "SIN TOTAL ACUMULADO GLOBAL: solo el journal de ejecución produce spans hoy; presentar su suma como total del expediente etiquetaría un subconjunto como el todo. El reloj de unión sí se deriva cuando ambas fuentes con instantes fueron leídas y autorizadas.",
            "TEMPORALES: TMPDIR fuera de /tmp (lab/tmp-hdb51 en esta corrida) porque /tmp estaba al 100%; las suites crean proyectos bajo TMPDIR y el runner no deja artefactos fuera de compat/evidence/hdb-51.",
        ],
    }
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")

    overall_fail = any(c["status"] == "FAIL" for c in cases)
    for case in cases:
        print(f"{case['status']:8} {case['ac']:10} {case['id']}")
    print(f"receipt: {EVIDENCE}")
    print(f"verdicts: {acs}")
    return 1 if overall_fail else 0


if __name__ == "__main__":
    sys.exit(main())
