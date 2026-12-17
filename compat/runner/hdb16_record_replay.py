#!/usr/bin/env python3
"""Reproducible HDB-16 (PAR-13) REST record/replay receipt with the pinned tool.

Runs the instrument named by AC7 (rust-anything app record --http / app replay)
over the finite REST surface of the local browser server, against the pinned
oracle and against the Rust candidate. The server is started with its real
options and a free port through PORT and `{port}`; readiness uses
`GET /api/status`, a real route of both servers, never an invented health
route.

The recording keeps one narrow normalizer for the semantic version digits
(`{"version":"x.y.z"}`), because the oracle reports its own version and the
candidate reports the port's; status, errors and every other body byte are
compared as recorded. Its report states what the instrument proves and what it
does not: WebSocket upgrade, event delivery and reconnection are credited by
the dedicated driver, not by a green REST replay.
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

from hdb16_fixture import RECORDED_FIXTURE_MTIME_ISO, copy_fixture  # noqa: E402
INPUTS = REPO_ROOT / "compat" / "pilot" / "par13-http-inputs.jsonl"
VERSIONED_CASES = REPO_ROOT / "compat" / "pilot" / "par13-recorded"
VERSIONED_RECORD = REPO_ROOT / "compat" / "pilot" / "par13-record.json"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-16" / "app-record-replay.json"
FIXTURE = REPO_ROOT / "compat" / "fixtures" / "hdb16-populated"
LOCK = REPO_ROOT / "compat" / "locks" / "rust-anything.lock"
ORACLE_NAME = "backlog-oracle-236629be"
VERSION_NORMALIZER = r"[0-9]+\.[0-9]+\.[0-9]+"
LAB_TOKEN = "<LAB>"
ORACLE_TOKEN = "<ORACLE>"
WORKSPACE_TOKEN = "<WORKSPACE>"

INSTRUMENT_SCOPE = {
    "proves": [
        "Cada caso REST finito grabado (metodo, ruta, estado, cabeceras no volatiles y cuerpo) responde igual en el oraculo fijado y en el candidato Rust, byte a byte salvo los digitos de la version semantica normalizados en '/api/version'.",
        "Las opciones de arranque grabadas son las reales de ambos servidores ('browser --port {port} --host 127.0.0.1', mas '--no-open' en el oraculo) y la disponibilidad se comprueba con 'GET /api/status', una ruta real.",
    ],
    "does_not_prove": [
        "El upgrade de WebSocket, la entrega de eventos, el ping/pong ni la reconexion: el instrumento graba peticiones HTTP y no un tunel WebSocket; eso lo acredita el driver propio.",
        "Las mutaciones HTTP ni el conflicto 409: el corpus grabado es de lectura; las mutaciones las compara el recibo diferencial.",
        "La UX del frontend: el smoke de navegador la acredita como conexion, no como experiencia completa.",
    ],
}

LIMITATIONS = [
    "El corpus grabado cubre las rutas REST finitas de lectura del inventario PAR-13; el WebSocket, el upgrade y la reconexion quedan en el driver Rust y en el recibo diferencial.",
    "La unica normalizacion declarada sustituye los digitos de version semantica en '/api/version' por '[..]'; no toca estados, errores ni el resto del cuerpo.",
    "El replay contra el oraculo solo caracteriza la grabacion: la evidencia Rust la aporta el replay del candidato exacto.",
    "El servidor se ejecuta sobre la copia del fixture en el laboratorio sin '--fresh': los GET del corpus no escriben y las rutas absolutas y 'lastModified' del fixture permanecen estables; el runner verifica que el arbol del proyecto no cambia.",
    "El corpus versionado es reubicable: guarda las rutas del laboratorio como <LAB>, <ORACLE> y <WORKSPACE> y el runner las materializa a la ruta real antes de reproducir; una segunda reproduccion en un laboratorio temporal distinto acredita que no depende de la ruta del laboratorio por defecto.",
    f"Git no versiona los mtimes del fixture: el runner copia el fixture y estampa de forma determinista el instante constante de la grabacion ({RECORDED_FIXTURE_MTIME_ISO}, 1797512666276000000 ns) antes de arrancar los servidores, de modo que 'lastModified' coincide con el corpus sin anadir normalizaciones.",
]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def find_workspace_root(start: Path) -> Path:
    for candidate in [start, *start.parents]:
        if (candidate / "lab" / "rust-anything").is_dir():
            return candidate
    return start


def find_oracle() -> Path | None:
    for parent in [REPO_ROOT, *REPO_ROOT.parents]:
        candidate = parent / "lab" / "oracle-bin" / ORACLE_NAME
        if candidate.exists():
            return candidate
    return None


def pinned_commit() -> str:
    text = LOCK.read_text(encoding="utf-8")
    match = re.search(r"^commit\s*=\s*\"?([0-9a-f]{40})\"?\s*$", text, re.MULTILINE)
    return match.group(1) if match else ""


def resolve_tool(override: str | None) -> Path:
    if override:
        return Path(override)
    env_path = os.environ.get("RUST_ANYTHING_BIN")
    if env_path:
        return Path(env_path)
    which = shutil.which("rust-anything")
    if which:
        return Path(which)
    fallback = Path("/var/mnt/DiscoChino2-fast/cargo-targets-lab-ra/release/rust-anything")
    return fallback if fallback.is_file() else Path(which or "")


def tree_digest(root: Path) -> dict[str, str]:
    entries: dict[str, str] = {}
    if not root.is_dir():
        return entries
    for path in sorted(root.rglob("*")):
        if path.is_file():
            entries[str(path.relative_to(root))] = sha256_file(path)
    return entries



def rewrite_tokens(path: Path, replacements: dict[str, str]) -> None:
    try:
        text = path.read_text(encoding="utf-8")
    except UnicodeDecodeError:
        return
    rewritten = text
    for old, new in replacements.items():
        if old:
            rewritten = rewritten.replace(old, new)
    if rewritten != text:
        path.write_text(rewritten, encoding="utf-8")


def sanitize_versioned_corpus(source: Path, lab: Path, oracle: Path, workspace: Path) -> None:
    """Copies a fresh recording into the versioned corpus with relocatable tokens."""
    if VERSIONED_CASES.exists():
        shutil.rmtree(VERSIONED_CASES)
    shutil.copytree(source, VERSIONED_CASES)
    replacements = {
        str(lab): LAB_TOKEN,
        str(oracle): ORACLE_TOKEN,
        str(workspace): WORKSPACE_TOKEN,
    }
    for path in VERSIONED_CASES.rglob("*"):
        if path.is_file():
            rewrite_tokens(path, replacements)


def materialize_versioned_corpus(lab: Path, oracle: Path, workspace: Path) -> None:
    """Replaces the corpus tokens with the paths of the current laboratory run."""
    destination = lab / "rust" / "app-cases"
    replacements = {
        LAB_TOKEN: str(lab),
        ORACLE_TOKEN: str(oracle),
        WORKSPACE_TOKEN: str(workspace),
    }
    for path in destination.rglob("*"):
        if path.is_file():
            rewrite_tokens(path, replacements)


def versioned_corpus_absolute_paths(workspace: Path, oracle: Path) -> list[str]:
    markers = [str(workspace), str(oracle)]
    hits: list[str] = []
    for path in [*VERSIONED_CASES.rglob("*"), VERSIONED_RECORD]:
        if not path.is_file():
            continue
        try:
            text = path.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            continue
        for marker in markers:
            if marker and marker in text:
                hits.append(f"{path.relative_to(REPO_ROOT)} contains {marker}")
    return hits


def versioned_corpus_uses_tokens() -> bool:
    body_files = [
        path
        for path in (VERSIONED_CASES / "http").glob("*.body")
        if path.is_file()
    ]
    bodies_have_token = any(
        LAB_TOKEN in path.read_text(encoding="utf-8", errors="replace")
        for path in body_files
    )
    config_file = VERSIONED_CASES / "rust-anything.json"
    config_has_token = config_file.is_file() and ORACLE_TOKEN in config_file.read_text(
        encoding="utf-8"
    )
    return bodies_have_token and config_has_token

def prepare_lab(lab: Path) -> None:
    copy_fixture(FIXTURE, lab)


def record_command(tool: str, oracle: Path, lab: Path, inputs: Path) -> list[str]:
    return [
        tool,
        "app",
        "record",
        str(lab),
        "--inputs",
        str(inputs),
        "--http",
        "--no-traps",
        "--ready",
        "GET /api/status",
        "--timeout",
        "30",
        "--name",
        "backlog",
        "--normalize",
        f"version={VERSION_NORMALIZER}",
        "--json",
        "--",
        str(oracle),
        "browser",
        "--port",
        "{port}",
        "--host",
        "127.0.0.1",
        "--no-open",
    ]


def run_record(command: list[str], workdir: Path) -> dict[str, Any]:
    process = subprocess.run(
        command, cwd=workdir, capture_output=True, text=True, timeout=3600
    )
    try:
        report = json.loads(process.stdout)
    except json.JSONDecodeError:
        return {
            "exit_code": process.returncode,
            "error": (process.stderr or process.stdout)[-2000:],
        }
    report["exit_code"] = process.returncode
    return report


def replay(
    tool: str, lab: Path, build: str | None
) -> dict[str, Any]:
    command = [tool, "app", "replay", str(lab), "--json"]
    if build:
        command += ["--build", build]
    process = subprocess.run(command, capture_output=True, text=True, timeout=1800)
    try:
        report = json.loads(process.stdout)
    except json.JSONDecodeError:
        return {
            "command": command,
            "exit_code": process.returncode,
            "passed": 0,
            "total": 0,
            "skipped": 0,
            "failures": [],
            "stderr": (process.stderr or process.stdout)[-1000:],
        }
    return {
        "command": command,
        "exit_code": process.returncode,
        "passed": report.get("passed", 0),
        "total": report.get("total", 0),
        "skipped": report.get("skipped", 0),
        "failures": report.get("failures", []),
        "stderr": "",
    }


def main() -> int:
    workspace = find_workspace_root(REPO_ROOT)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tool", default=os.environ.get("HDB16_RA_TOOL", ""))
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--oracle", default="")
    parser.add_argument("--lab", default=str(workspace / "lab" / "ra-hdb16"))
    parser.add_argument("--inputs", default=str(INPUTS))
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    parser.add_argument("--record", action="store_true", help="run app record before the replays")
    args = parser.parse_args()

    tool = str(resolve_tool(args.tool))
    lab = Path(args.lab).resolve()
    candidate = Path(args.candidate_bin).resolve()
    inputs_path = Path(args.inputs).resolve()
    oracle = Path(args.oracle).resolve() if args.oracle else find_oracle()
    if oracle is None or not oracle.exists():
        print(json.dumps({"outcome": "BLOCKED", "reason": "pinned oracle not found"}))
        return 1
    cases = [
        json.loads(line)
        for line in inputs_path.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]

    prepare_lab(lab)
    record_report: dict[str, Any] = {}
    if args.record or not VERSIONED_CASES.exists():
        command = record_command(tool, oracle, lab, inputs_path)
        record_report = run_record(command, workspace)
        if record_report.get("exit_code") != 0 or "error" in record_report:
            print(json.dumps({"outcome": "FAIL", "stage": "record", "report": record_report}))
            return 1
        sanitize_versioned_corpus(
            lab / "rust" / "app-cases", lab, oracle, workspace
        )
        materialize_versioned_corpus(lab, oracle, workspace)
        record_text = json.dumps(record_report, indent=2, sort_keys=True) + "\n"
        for old, token in [
            (str(lab), LAB_TOKEN),
            (str(oracle), ORACLE_TOKEN),
            (str(workspace), WORKSPACE_TOKEN),
        ]:
            if old:
                record_text = record_text.replace(old, token)
        VERSIONED_RECORD.parent.mkdir(parents=True, exist_ok=True)
        VERSIONED_RECORD.write_text(record_text, encoding="utf-8")
    else:
        shutil.copytree(VERSIONED_CASES, lab / "rust" / "app-cases")
        materialize_versioned_corpus(lab, oracle, workspace)
        record_report = json.loads(VERSIONED_RECORD.read_text(encoding="utf-8"))

    corpus = lab / "rust" / "app-cases" / "http"
    config = json.loads((lab / "rust" / "app-cases" / "rust-anything.json").read_text(encoding="utf-8"))
    fixture_digest = tree_digest(FIXTURE / "backlog")
    before_digest = tree_digest(lab / "backlog")

    original_replay = replay(tool, lab, None)
    candidate_command = f"{candidate} browser --port {{port}} --host 127.0.0.1"
    candidate_replay = replay(tool, lab, candidate_command)
    after_digest = tree_digest(lab / "backlog")

    relocation_lab = Path(tempfile.mkdtemp(prefix="hdb16-relocated-"))
    try:
        prepare_lab(relocation_lab)
        shutil.copytree(VERSIONED_CASES, relocation_lab / "rust" / "app-cases")
        materialize_versioned_corpus(relocation_lab, oracle, workspace)
        relocated_before = tree_digest(relocation_lab / "backlog")
        relocated_replay = replay(tool, relocation_lab, candidate_command)
        relocated_after = tree_digest(relocation_lab / "backlog")
    finally:
        shutil.rmtree(relocation_lab, ignore_errors=True)

    expected = len(cases)
    versioned_absolute_hits = versioned_corpus_absolute_paths(workspace, oracle)
    relocated_summary = {
        key: value
        for key, value in relocated_replay.items()
        if key != "command"
    }
    http_config = config.get("http") or {}
    recorded_names = sorted(path.stem for path in corpus.glob("*.toml"))
    checks = {
        "recorded_cases_match_inputs": len(recorded_names) == expected
        and recorded_names == sorted(case["name"] for case in cases),
        "no_broad_normalizer": not config.get("normalize")
        and set((config.get("normalizers") or {}).keys()) == {"version"}
        and config.get("normalizers", {}).get("version") == VERSION_NORMALIZER,
        "readiness_uses_real_route": http_config.get("ready_request") == "GET /api/status",
        "free_port_through_placeholder": http_config.get("port") is None
        and "{port}" in config.get("run", []),
        "server_command_uses_real_options": config.get("run")
        == [
            str(oracle),
            "browser",
            "--port",
            "{port}",
            "--host",
            "127.0.0.1",
            "--no-open",
        ],
        "original_vs_original_all_passed": original_replay["total"] == expected
        and original_replay["passed"] == expected
        and original_replay["exit_code"] == 0,
        "candidate_vs_oracle_all_passed": candidate_replay["total"] == expected
        and candidate_replay["passed"] == expected
        and candidate_replay["exit_code"] == 0,
        "project_tree_unchanged_by_replay": before_digest == after_digest == fixture_digest,
        "versioned_corpus_uses_relocatable_tokens": versioned_corpus_uses_tokens(),
        "versioned_corpus_has_no_absolute_workspace_path": not versioned_absolute_hits,
        "relocated_lab_replay_all_passed": relocated_replay["total"] == expected
        and relocated_replay["passed"] == expected
        and relocated_replay["exit_code"] == 0
        and relocated_before == relocated_after == fixture_digest,
    }

    tool_version = subprocess.run(
        [tool, "--version"], capture_output=True, text=True
    ).stdout.strip()
    candidate_version = subprocess.run(
        [str(candidate), "--version"], capture_output=True, text=True
    ).stdout.strip()
    workspace_head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=REPO_ROOT, capture_output=True, text=True
    ).stdout.strip()
    workspace_dirty = bool(
        subprocess.run(
            ["git", "status", "--porcelain"], cwd=REPO_ROOT, capture_output=True, text=True
        ).stdout.strip()
    )

    evidence = {
        "schema": "hodei-boards/hdb16-app@1",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": {"head": workspace_head, "dirty": workspace_dirty},
        "tool": {
            "name": "rust-anything",
            "pinned_commit": pinned_commit(),
            "path": tool,
            "sha256": sha256_file(Path(tool)),
            "version": tool_version,
            "checkout": str(workspace / "lab" / "rust-anything"),
        },
        "candidate": {
            "path": str(candidate),
            "sha256": sha256_file(candidate),
            "version": candidate_version,
        },
        "oracle": {
            "path": str(oracle),
            "sha256": sha256_file(oracle),
        },
        "fixture": str(FIXTURE.relative_to(REPO_ROOT)),
        "lab": str(lab),
        "corpus": str(corpus),
        "instrument_scope": INSTRUMENT_SCOPE,
        "inputs": {
            "path": str(inputs_path.relative_to(REPO_ROOT)),
            "sha256": sha256_file(inputs_path),
            "count": expected,
            "cases": [case["name"] for case in cases],
        },
        "record": {
            "command": record_command("rust-anything", Path("lab/oracle-bin") / ORACLE_NAME, Path("<lab>"), Path("compat/pilot/par13-http-inputs.jsonl")),
            "receipt": str(VERSIONED_RECORD.relative_to(REPO_ROOT)),
            "versioned_cases": str(VERSIONED_CASES.relative_to(REPO_ROOT)),
            "reported": {
                "cases": record_report.get("cases", 0),
                "examples": record_report.get("examples", 0),
                "inputs": record_report.get("inputs", 0),
                "traps": record_report.get("traps", 0),
                "noisy": record_report.get("noisy", []),
                "noise": record_report.get("noise", []),
                "unstable": record_report.get("unstable", []),
                "timed_out": record_report.get("timed_out", []),
                "recorded": len(record_report.get("recorded", [])),
            },
            "config": {
                "run": config.get("run", []),
                "http": http_config,
                "normalize": config.get("normalize", []),
                "normalizers": config.get("normalizers", {}),
                "candidate_build": candidate_command,
            },
            "corpus_cases": len(recorded_names),
        },
        "normalizations": {
            "declared": {"version": VERSION_NORMALIZER},
            "effect": "Sustituye unicamente los digitos de la version semantica en '/api/version' por '[..]'; no cambia estados, errores ni el resto del cuerpo.",
            "relocatable_corpus": {
                "tokens": {
                    "lab": LAB_TOKEN,
                    "oracle": ORACLE_TOKEN,
                    "workspace": WORKSPACE_TOKEN,
                },
                "effect": "El corpus versionado guarda rutas del laboratorio con marcadores; antes de reproducir, el runner los materializa a la ruta real del laboratorio de esta ejecucion. No normaliza respuestas: el replay compara byte a byte contra el cuerpo materializado.",
                "absolute_workspace_paths_found": versioned_absolute_hits,
            },
            "absent": [
                "timestamps",
                "uuids",
                "key-order",
                "rutas de error",
                "cualquier normalizador de cuerpo o cabeceras",
            ],
        },
        "original_vs_original": {
            **original_replay,
            "note": "El replay contra el oraculo solo caracteriza la grabacion: no acredita avance Rust.",
        },
        "candidate_vs_oracle": candidate_replay,
        "relocated_lab_replay": {
            **relocated_summary,
            "lab": "<RELOCATED_TEMP_DIR>",
            "note": "Replay del candidato sobre otra copia del fixture en un laboratorio temporal distinto, con el corpus versionado materializado en esa ruta.",
        },
        "checks": checks,
        "outcome": "PASS" if all(checks.values()) else "FAIL",
        "reason": None if all(checks.values()) else "some checks failed",
        "limitations": LIMITATIONS,
    }
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(evidence, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps({"outcome": evidence["outcome"], "cases": expected, "checks": checks}, ensure_ascii=False))
    return 0 if evidence["outcome"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
