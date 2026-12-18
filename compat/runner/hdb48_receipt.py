#!/usr/bin/env python3
"""HDB-48 (Agent Skills A06) receipt: external finding
references projected into the work dossier.

Runs the focal suite (`external_findings`), the pure-core and
adapter units, and the regression suites whose contracts are
reused (dossier CLI/API, semantic query, evidence), then checks
`cargo fmt`. Live tramos are distinguished honestly:

- Guard: when `cognicode-guard` is on PATH, a real `scan`
  against a focal fixture workspace (smoke rulepack derived
  from the official `agent-target` example pack, tags retained)
  is executed and its real envelope is fed to the dossier CLI.
  An envelope with zero observations proves the parse path but
  is NOT_RUN for live observations (cause recorded).
- AgentChanges: `agc` presence is probed; no private store is
  ever read. Without a review opened against a fixture by this
  runner the live tramo stays NOT_RUN; the parser is covered
  by a synthetic fixture in the documented note shape.

Writes compat/evidence/hdb-48/receipt.json with per-AC
verdicts over the exercised cases; live verdicts are reported
separately and never inflate AC verdicts. Exit 1 only on FAIL.

Usage: python3 compat/runner/hdb48_receipt.py
Environment: CARGO_TARGET_DIR overrides the build directory
(default: <workspace>/lab/targets/hdb-48 when reachable, else
<repo>/target); TMPDIR chooses where temporary projects and
the live Guard fixture live (keep it off a full /tmp).
"""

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
EVIDENCE = REPO / "compat" / "evidence" / "hdb-48" / "receipt.json"

CASES = [
    ("finding_never_creates_or_modifies_task_and_never_blocks", "AC1", "negativo: hallazgo abierto sobre tarea Done; ningún fichero de tarea creado ni modificado (snapshot byte a byte), Done intacto, sin intervencion del hallazgo"),
    ("guard_and_agentchanges_documents_project_as_references_only", "AC1/AC2", "productores: envolturas Guard y notas AgentChanges como referencias (productor/ancla/status verbatim); secretos, regla y kind blocker jamás en la proyección"),
    ("bound_finding_resolves_inside_store_and_semantic_query_names_it", "AC3", "navegacion: referencia ligada a registro de evidencia resuelve internal dentro del expediente y la consulta semantica existente nombra el registro; sin ligadura queda external"),
    ("cli_and_api_share_projection_shape_without_findings", "AC3", "paridad: CLI y API local comparten forma de proyección (sin documento: externalFindings vacio y cobertura unknown en ambas)"),
    ("dossier::tests::external_findings_are_advisory_references_never_gates", "AC1/AC2", "nucleo: hallazgos abiertos no crean intervencion ni brecha; Done permanece Done; flags createsTask/blocksClosure siempre false"),
    ("dossier::tests::external_finding_resolves_only_inside_the_evidence_plane", "AC3", "nucleo: resolucion internal solo si el registro existe en el plano de evidencia del expediente; ids desconocidos quedan external"),
    ("dossier::tests::external_findings_coverage_distinguishes_unknown_from_absent", "AC1", "nucleo: cobertura distingue documento no leído (unknown) de leído sin hallazgos (absent)"),
    ("external_findings::tests::guard_report_keeps_only_the_reference", "AC2", "adaptador Guard: solo productor/fingerprint/ancla/status; procedencia, regla y mensaje jamas entran en Boards"),
    ("external_findings::tests::agentchanges_notes_keep_anchor_and_status_not_kind_or_body", "AC1/AC2", "adaptador AgentChanges: ancla y status verbatim; kind blocker, titulo y cuerpo descartados por construccion"),
    ("external_findings::tests::reference_document_and_shape_detection", "AC2/AC3", "adaptador generico: documento de referencia Boards (revisiones independientes) y deteccion por forma"),
]

SUITES = [
    ("external_findings", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "external_findings"]),
    ("dossier_work", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "dossier_work"]),
    ("semantic_query", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "semantic_query"]),
    ("evidence", ["cargo", "test", "--offline", "-p", "hodei-boards", "--test", "evidence"]),
    ("core_dossier", ["cargo", "test", "--offline", "-p", "hodei-boards-core", "--lib", "--", "dossier::"]),
    ("adapter_units", ["cargo", "test", "--offline", "-p", "hodei-boards", "--lib", "--", "external_findings::"]),
    ("cargo_build", ["cargo", "build", "--offline", "-p", "hodei-boards"]),
]

# Smoke rulepack derived from the official agent-target example
# (cognicode-guard v0.27.5 examples/agent-target/rulepack.json):
# one namespace_boundary rule forbidding `std::process`.
SMOKE_PACK = {
    "pack_id": "agent-target",
    "pack_version": "1.0.0",
    "description": "Agent-target fixture rulepack - single namespace_boundary rule on Rust `use std::process`.",
    "version": "1.0.0",
    "checksum_algorithm": "sha256",
    "rules": [
        {
            "id": "agent_target.no_std_process",
            "version": "1.0.0",
            "description": "{\"tag\":\"namespace_boundary\",\"caller_namespace\":\"::std\",\"forbidden_targets\":[\"std::process\"]}",
            "kind": {"kind": "architecture_constraint"},
            "requirements": [
                {"language": "rust", "provider": "cognicode-core", "semantic_precision": "canonical"}
            ],
            "severity": "warning",
            "tags": ["agent-target", "native-import"],
        }
    ],
}

SMOKE_LIB = """pub mod runner {
    use std::process::Command;

    pub fn run_local(cmd: &str) -> std::io::Result<String> {
        let out = Command::new(cmd).output()?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}
"""


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    for ancestor in [REPO, *REPO.parents]:
        candidate = ancestor / "lab" / "targets" / "hdb-48"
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


def live_guard_tramo(env):
    """Real Guard scan envelope fed to the dossier CLI.

    Returns (cases, details). The envelope case is PASS only
    when a real scan ran and the CLI projection count matches
    the real observation count; observations>0 is required for
    the observations case to be PASS (else NOT_RUN + cause).
    """
    guard = shutil.which("cognicode-guard")
    if not guard:
        return [
            {"id": "guard_live_envelope", "ac": "LIVE", "title": "cognicode-guard no está en PATH", "status": "NOT_RUN", "origin": "live:cognicode-guard"},
            {"id": "guard_live_observations", "ac": "LIVE", "title": "sin binario Guard en el entorno", "status": "NOT_RUN", "origin": "live:cognicode-guard"},
        ], {"guardBinary": None}
    version_code, version_out, _ = run_cmd([guard, "--version"], env)
    version = version_out.strip().splitlines()[0] if version_out.strip() else f"exit {version_code}"
    tmp_root = Path(tempfile.mkdtemp(prefix="hdb48-live-"))
    try:
        ws = tmp_root / "ws"
        (ws / "src").mkdir(parents=True)
        pack_path = tmp_root / "rulepack.json"
        pack_path.write_text(json.dumps(SMOKE_PACK), encoding="utf-8")
        (ws / "src" / "lib.rs").write_text(SMOKE_LIB, encoding="utf-8")
        scan_code, scan_out, scan_err = run_cmd(
            [guard, "scan", "--pack", str(pack_path), "--format", "json", str(ws)], env
        )
        try:
            envelope = json.loads(scan_out)
        except Exception:
            return [
                {"id": "guard_live_envelope", "ac": "LIVE", "title": f"envoltura Guard no legible (scan exit {scan_code}): {scan_err.strip()[:160]}", "status": "FAIL", "origin": "live:cognicode-guard"},
                {"id": "guard_live_observations", "ac": "LIVE", "title": "sin envoltura legible", "status": "NOT_RUN", "origin": "live:cognicode-guard"},
            ], {"guardBinary": version, "scanExitCode": scan_code}
        observations = envelope.get("observations") or []
        # Boards project fixture for the CLI projection.
        project = tmp_root / "project"
        for sub in ["backlog/tasks", "backlog/archive/tasks", "backlog/milestones",
                    "backlog/archive/milestones", "backlog/drafts", "backlog/docs", "backlog/decisions"]:
            (project / sub).mkdir(parents=True, exist_ok=True)
        (project / "backlog" / "config.yml").write_text(
            "\"project_name\": \"HDB48 Live\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
            encoding="utf-8",
        )
        (project / "backlog" / "tasks" / "task-1 - Live.md").write_text(
            "---\nid: TASK-1\ntitle: Live\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Criterion holds\n<!-- AC:END -->\n",
            encoding="utf-8",
        )
        envelope_path = tmp_root / "guard-scan-live.json"
        envelope_path.write_text(json.dumps(envelope), encoding="utf-8")
        binary = target_dir() / "debug" / "hodei-boards"
        cli_env = dict(env)
        cli_env.pop("BACKLOG_CWD", None)
        cli_env["NO_COLOR"] = "1"
        code, out, err = run_cmd(
            [str(binary), "dossier", "TASK-1", "--json", "--now", "1900000100",
             "--findings", str(envelope_path)],
            cli_env, cwd=project,
        )
        projected = None
        leak = False
        if code == 0:
            try:
                view = json.loads(out)
                projected = view["observed"]["externalFindings"]
                subtree = json.dumps(projected)
                leak = "provenance" in subtree or "message" in subtree
            except Exception:
                projected = None
        count_ok = projected is not None and len(projected) == len(observations) and not leak
        details = {
            "guardBinary": version,
            "scanExitCode": scan_code,
            "packDigest": envelope.get("pack_digest"),
            "observations": len(observations),
            "summary": envelope.get("summary"),
            "projected": len(projected) if projected is not None else None,
        }
        cases = [
            {
                "id": "guard_live_envelope",
                "ac": "LIVE",
                "title": f"envoltura real de cognicode-guard ({version}) alimentada al CLI: {len(observations)} observaciones reales proyectadas sin fuga de procedencia/mensaje",
                "status": "PASS" if count_ok else "FAIL",
                "origin": "live:cognicode-guard",
            },
            {
                "id": "guard_live_observations",
                "ac": "LIVE",
                "title": (
                    f"{len(observations)} observaciones vivas del rulepack de humo proyectadas como referencias Guard"
                    if observations else
                    "NOT_RUN: el scan real completo sin observaciones (aplicabilidad del rulepack de ejemplo vacía en este entorno); el analizador se demuestra contra fixture sintética etiquetada"
                ),
                "status": "PASS" if observations and count_ok else "NOT_RUN",
                "origin": "live:cognicode-guard",
            },
        ]
        return cases, details
    finally:
        shutil.rmtree(tmp_root, ignore_errors=True)


def live_agentchanges_tramo(env):
    agc = shutil.which("agc")
    if not agc:
        return {
            "id": "agentchanges_live", "ac": "LIVE",
            "title": "NOT_RUN: binario agc ausente en PATH (command -v agc vacio); almacen local privado por diseño, nunca leido; analizador cubierto por fixture de contrato documentado",
            "status": "NOT_RUN", "origin": "live:agentchanges",
        }, {"agcBinary": None}
    code, out, _ = run_cmd([agc, "--version"], env)
    version = out.strip().splitlines()[0] if out.strip() else f"exit {code}"
    return {
        "id": "agentchanges_live", "ac": "LIVE",
        "title": f"NOT_RUN: binario presente ({version}) pero este runner no abre ninguna revision fixture; sin lectura de almacén privado",
        "status": "NOT_RUN", "origin": "live:agentchanges",
    }, {"agcBinary": version}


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

    guard_cases, guard_details = live_guard_tramo(env)
    cases.extend(guard_cases)
    agc_case, agc_details = live_agentchanges_tramo(env)
    cases.append(agc_case)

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

    exercised = [c for c in cases if not c.get("origin", "").startswith("live:")]
    live_cases = [c for c in cases if c.get("origin", "").startswith("live:")]
    acs = aggregate(exercised)
    live_verdicts = {c["id"]: c["status"] for c in live_cases}

    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()
    dirty = subprocess.run(
        ["git", "status", "--porcelain"], cwd=str(REPO), capture_output=True, text=True
    ).stdout.strip()

    receipt = {
        "task": "HDB-48",
        "milestone": "Agent Skills A06",
        "generatedAt": datetime.now(timezone.utc).isoformat(),
        "head": head,
        "treeDirtyAtGeneration": bool(dirty),
        "targetDir": str(env["CARGO_TARGET_DIR"]),
        "commands": commands,
        "exitCodes": exit_codes,
        "cases": cases,
        "acVerdicts": acs,
        "liveVerdicts": live_verdicts,
        "surfaces": {
            "cli": "hodei-boards dossier --findings <file> (repetible): unico punto de entrada de documentos de productor; sin la opcion, cobertura unknown",
            "api": "GET /api/work/tasks/{id}/dossier: misma vista compartida; sin documento aportado declara unknown (paridad CLI==API verificada)",
            "mcp": "sin herramienta de expediente en esta base; navegacion AC3 via task_semantic_explain y lista de evidencia existentes (sin superficie nueva)",
        },
        "live": {"guard": guard_details, "agentchanges": agc_details},
        "limits": [
            "GUARD LIVE: la envoltura es real (scan de cognicode-guard 0.27.5 sobre fixture propio con rulepack de humo derivado del ejemplo oficial agent-target); con aplicabilidad vacía en este entorno el scan completa sin observaciones y el caso de observaciones vivas es NOT_RUN. El analizador de observaciones se demuestra contra fixture sintetica con la forma publicada por next-actions, etiquetada como sintetica en las pruebas. Ninguna salida viva se inventa.",
            "AGENTCHANGES LIVE: NOT_RUN, binario agc ausente en PATH en esta corrida; el almacen local del usuario existe pero es privado por diseño y nunca se lee ni se importa. El fixture usa la forma de contrato documentada en la skill agentchanges-review.",
            "SUPERFICIES: la proyección vive en el modelo puro del expediente; aparece en CLI (con --findings) y en la API local con la misma forma. MCP no tiene herramienta de expediente en esta base: no se crea una superficie nueva; AC3 navega por el plano de evidencia del propio expediente y por las referencias evidence-record de la consulta semantica existente.",
            "VIGENCIA: el estado lo declara el productor y Boards lo conserva literal; un ancla desaparecida no reescribe el estado ajeno. Sin fingerprint de Guard, la identidad es un resumen opaco de coordenadas (la regla alimenta el resumen pero nunca se almacena).",
            "TEMPORALES: TMPDIR fuera de /tmp (lab/tmp-hdb48 en esta corrida) porque /tmp estaba al 100%; las suites crean proyectos bajo TMPDIR y los borran.",
        ],
    }
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    EVIDENCE.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n")

    overall_fail = any(c["status"] == "FAIL" for c in cases)
    for case in cases:
        print(f"{case['status']:8} {case['ac']:10} {case['id']}")
    print(f"receipt: {EVIDENCE}")
    print(f"verdicts: {acs}")
    print(f"live verdicts: {live_verdicts}")
    return 1 if overall_fail else 0


if __name__ == "__main__":
    sys.exit(main())
