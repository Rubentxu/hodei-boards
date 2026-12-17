#!/usr/bin/env python3
"""HDB-7 (PAR-10) cross-implementation roundtrip for document management.

Creates and edits managed documents and ordinary Markdown files with the Rust
candidate and the pinned oracle, cross-reads the results, checks the archived
read-only boundary and verifies that invalid paths fail before writing. The
script writes a reproducible JSON receipt and never downloads anything.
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

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_LOCK = REPO_ROOT / "compat" / "oracle.lock"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-7" / "roundtrip.json"
FIXTURE = REPO_ROOT / "compat" / "fixtures" / "hdb7-docs"
TIMESTAMP_RE = re.compile(
    r"\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2}(?:[.,]\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?)?\b"
)

LIMITATIONS = [
    "La paridad evaluada de mensajes cubre las salidas de gestión documental (create/update/view/list/archive/restore/delete). La ayuda --help mantiene el estilo conciso del producto y no replica literalmente la ayuda de commander del oráculo.",
    "doc search queda fuera de este corte y pertenece a PAR-09/HDB-15.",
    "El parser/serializador YAML de documentos propios replica los casos observados: campos propios, listas en bloque, comillas, preservación cruda de claves ajenas y rechazo conservador de referencias. Construcciones YAML exóticas no cubiertas por los escenarios (mapas raíz en flujo, escalares de bloque multilínea en claves ajenas con alias, claves explícitas ?) pueden divergir.",
    "Los locks de documento de Rust son fail-closed y no reclaman locks obsoletos; el oráculo reclaima directorios stale tras 10s. Limitación heredada de HDB-5.",
    "El descubrimiento de documentos no escanea IDs reservados en ramas Git; solo docs y archive/docs.",
]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def load_toml(path: Path) -> dict[str, Any]:
    import tomllib

    return tomllib.loads(path.read_text(encoding="utf-8"))


def workspace_root() -> Path:
    for candidate in [REPO_ROOT, *REPO_ROOT.parents]:
        if (candidate / "lab" / "backlog-md-oracle").exists():
            return candidate
    return REPO_ROOT.parent


def resolve_oracle(lock: dict[str, Any], override: str | None) -> Path:
    if override:
        return Path(override)
    return workspace_root() / lock["executable"]["path"]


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


def normalize(text: str, workdir: Path) -> str:
    text = text.replace(str(workdir), "<WORKDIR>")
    text = text.replace(str(workdir.resolve()), "<WORKDIR>")
    return TIMESTAMP_RE.sub("<TIMESTAMP>", text)


def run(binary: Path, workdir: Path, args: list[str]) -> dict[str, Any]:
    env = dict(os.environ)
    env.update({"NO_COLOR": "1", "TZ": "UTC", "LC_ALL": "C.UTF-8"})
    env.pop("BACKLOG_CWD", None)
    completed = subprocess.run(
        [str(binary), *args],
        cwd=workdir,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=30,
    )
    return {
        "args": args,
        "exit_code": completed.returncode,
        "stdout": normalize(completed.stdout, workdir),
        "stderr": normalize(completed.stderr, workdir),
    }


def tree(workdir: Path) -> dict[str, str]:
    files: dict[str, str] = {}
    for path in sorted(workdir.rglob("*")):
        if path.is_file():
            files[path.relative_to(workdir).as_posix()] = sha256_file(path)
    return files


def fresh(fixture: Path, destination: Path) -> Path:
    shutil.copytree(fixture, destination)
    return destination


def case(outcome: bool, detail: str) -> dict[str, Any]:
    return {"outcome": "PASS" if outcome else "FAIL", "detail": detail}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--oracle-bin", default=None)
    parser.add_argument("--lock", default=str(DEFAULT_LOCK))
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    args = parser.parse_args()

    lock = load_toml(Path(args.lock))
    oracle = resolve_oracle(lock, args.oracle_bin).resolve()
    candidate = Path(args.candidate_bin).resolve()
    output = Path(args.output)
    log_path = output.with_suffix(".log")

    receipt: dict[str, Any] = {
        "schema": "hodei-boards/hdb7-roundtrip@1",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": git_state(),
        "oracle": {
            "commit": lock["snapshot"]["commit"],
            "source_digest": lock["snapshot"]["source_digest"],
            "path": str(oracle),
            "sha256": sha256_file(oracle) if oracle.is_file() else None,
        },
        "candidate": {
            "path": str(candidate),
            "sha256": sha256_file(candidate) if candidate.is_file() else None,
            "version": None,
        },
        "cases": [],
        "limitations": LIMITATIONS,
        "outcome": "BLOCKED",
        "reason": None,
        "steps": [],
    }
    if not oracle.is_file() or not candidate.is_file():
        receipt["reason"] = "oracle or candidate executable is missing"
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(json.dumps(receipt, indent=2, ensure_ascii=False))
        return 1
    version = subprocess.run(
        [str(candidate), "--version"], capture_output=True, text=True, timeout=10
    )
    receipt["candidate"]["version"] = version.stdout.strip() if version.returncode == 0 else None

    def record(workdir: Path, binary: Path, label: str, argv: list[str]) -> dict[str, Any]:
        result = run(binary, workdir, argv)
        receipt["steps"].append({"workdir": label, **result})
        return result

    with tempfile.TemporaryDirectory(prefix="hodei-hdb7-roundtrip-") as temporary:
        root = Path(temporary)

        # Case 1: Rust creates and edits; the oracle reads and edits back.
        work = fresh(FIXTURE, root / "cross")
        created = record(work, candidate, "cross", ["doc", "create", "Rust Created", "-t", "guide", "-p", "cross/area"])
        updated = record(
            work,
            candidate,
            "cross",
            [
                "doc", "update", "doc-6", "--title", "Rust Created Updated", "--content",
                "# From Rust\n\nBody\n", "--tags", "rust,interop",
            ],
        )
        created_file = work / "backlog/docs/cross/area/doc-6 - Rust-Created-Updated.md"
        oracle_view = record(work, oracle, "cross", ["doc", "view", "doc-6", "--plain"])
        oracle_list = record(work, oracle, "cross", ["doc", "list"])
        oracle_edit = record(
            work,
            oracle,
            "cross",
            ["doc", "update", "doc-6", "--title", "Oracle Edited", "--content", "Oracle body\n"],
        )
        candidate_view = record(work, candidate, "cross", ["doc", "view", "doc-6"])
        candidate_edit = record(
            work, candidate, "cross", ["doc", "update", "doc-6", "--content", "Back to Rust\n"]
        )
        oracle_view_back = record(work, oracle, "cross", ["doc", "view", "doc-6"])
        ok1 = all(
            step["exit_code"] == 0
            for step in [created, updated, oracle_view, oracle_list, oracle_edit, candidate_view, candidate_edit, oracle_view_back]
        )
        ok1 = (
            ok1
            and not created_file.exists()
            and (work / "backlog/docs/cross/area/doc-6 - Oracle-Edited.md").is_file()
            and "From Rust" in oracle_view["stdout"]
            and "doc-6" in oracle_list["stdout"]
            and "Oracle body" in candidate_view["stdout"]
            and "Back to Rust" in oracle_view_back["stdout"]
        )
        receipt["cases"].append(
            {
                "id": "rust-creates-oracle-reads-and-edits",
                **case(
                    ok1,
                    "Rust crea y edita doc-6; el oráculo lo abre, lista y edita; Rust relee y edita de vuelta; el fichero final es cross/area/doc-6 - Oracle-Edited.md",
                ),
            }
        )

        # Case 2: Oracle creates; Rust reads and edits back.
        oracle_created = record(
            work, oracle, "cross", ["doc", "create", "Oracle Created", "-t", "specification", "-p", "from/oracle"]
        )
        rust_view = record(work, candidate, "cross", ["doc", "view", "doc-7"])
        rust_edit = record(
            work,
            candidate,
            "cross",
            ["doc", "update", "doc-7", "--title", "Rust Edited Oracle", "--content", "Rust edit\n", "--tags", "x"],
        )
        oracle_view2 = record(work, oracle, "cross", ["doc", "view", "doc-7"])
        ok2 = (
            all(step["exit_code"] == 0 for step in [oracle_created, rust_view, rust_edit, oracle_view2])
            and (work / "backlog/docs/from/oracle/doc-7 - Rust-Edited-Oracle.md").is_file()
            and "Rust edit" in oracle_view2["stdout"]
        )
        receipt["cases"].append(
            {
                "id": "oracle-creates-rust-reads-and-edits",
                **case(ok2, "El oráculo crea doc-7; Rust lo abre y edita; el oráculo relee el cambio"),
            }
        )

        # Case 3: Archived boundary across implementations.
        arch_rust = record(work, candidate, "cross", ["doc", "archive", "doc-6"])
        arch_view_oracle = record(work, oracle, "cross", ["doc", "view", "doc-6"])
        arch_update_oracle = record(
            work, oracle, "cross", ["doc", "update", "doc-6", "--title", "Blocked"]
        )
        arch_restore_oracle = record(work, oracle, "cross", ["doc", "restore", "doc-6"])
        arch_view_rust = record(work, candidate, "cross", ["doc", "view", "doc-6"])
        arch_archive_rust = record(work, candidate, "cross", ["doc", "archive", "doc-6"])
        arch_delete_oracle = record(work, oracle, "cross", ["doc", "delete", "doc-6"])
        arch_view_after = record(work, candidate, "cross", ["doc", "view", "doc-6"])
        ok3 = (
            arch_rust["exit_code"] == 0
            and arch_view_oracle["exit_code"] == 0
            and arch_view_oracle["stdout"].startswith("This document is archived and read-only.")
            and arch_update_oracle["exit_code"] == 1
            and "Archived documents are read-only." in arch_update_oracle["stderr"]
            and arch_restore_oracle["exit_code"] == 0
            and arch_view_rust["exit_code"] == 0
            and not arch_view_rust["stdout"].startswith("This document is archived and read-only.")
            and arch_archive_rust["exit_code"] == 0
            and arch_delete_oracle["exit_code"] == 0
            and arch_view_after["exit_code"] == 1
        )
        receipt["cases"].append(
            {
                "id": "archived-read-only-boundary-cross-implementation",
                **case(
                    ok3,
                    "Rust archiva doc-6; el oráculo lo ve archivado y rechaza editarlo; el oráculo restaura; Rust archiva y el oráculo elimina; Rust deja de encontrarlo",
                ),
            }
        )

        # Case 4: Ordinary Markdown file cross-editing.
        file_rust = record(
            work,
            candidate,
            "cross",
            ["doc", "update", "./notes/Manual.md", "--title", "Rust Manual", "--content", "Rust manual body\n"],
        )
        file_oracle_view = record(work, oracle, "cross", ["doc", "view", "./notes/Manual.md"])
        file_oracle_edit = record(
            work, oracle, "cross", ["doc", "update", "./notes/Manual.md", "--title", "Oracle Manual"]
        )
        file_rust_view = record(work, candidate, "cross", ["doc", "view", "./notes/Manual.md"])
        ok4 = (
            all(step["exit_code"] == 0 for step in [file_rust, file_oracle_view, file_oracle_edit, file_rust_view])
            and "Rust manual body" in file_oracle_view["stdout"]
            and "Oracle Manual" in file_rust_view["stdout"]
        )
        receipt["cases"].append(
            {
                "id": "plain-markdown-file-cross-editing",
                **case(ok4, "Rust y oráculo editan ./notes/Manual.md alternativamente conservando cuerpo y título"),
            }
        )

        # Case 5: Invalid paths fail before writing and leave the tree intact.
        invalid_work = fresh(FIXTURE, root / "invalid")
        before = tree(invalid_work)
        attempts = [
            record(invalid_work, candidate, "invalid", ["doc", "create", "Evil", "-t", "guide", "-p", "../evil.md"]),
            record(invalid_work, candidate, "invalid", ["doc", "create", "Evil", "-t", "guide", "-p", "/tmp/evil.md"]),
            record(invalid_work, candidate, "invalid", ["doc", "create", "Evil", "-t", "guide", "-p", "a/../../evil.md"]),
            record(
                invalid_work,
                candidate,
                "invalid",
                ["doc", "update", "./notes/Manual.md", "--tags", "x"],
            ),
        ]
        after = tree(invalid_work)
        locks_dir = invalid_work / "backlog/.locks"
        lock_files = [path for path in locks_dir.rglob("*") if path.is_file()] if locks_dir.exists() else []
        ok5 = (
            all(step["exit_code"] == 1 for step in attempts)
            and before == after
            and not lock_files
        )
        receipt["cases"].append(
            {
                "id": "invalid-paths-and-file-metadata-rejections-leave-tree-intact",
                **case(
                    ok5,
                    "Rutas con traversal/absolutas y metadatos no editables de fichero fallan con exit 1 sin modificar ni crear ficheros ni locks",
                ),
            }
        )

    receipt["outcome"] = (
        "PASS"
        if receipt["cases"] and all(entry["outcome"] == "PASS" for entry in receipt["cases"])
        else "FAIL"
    )
    if receipt["outcome"] != "PASS":
        receipt["reason"] = "one or more cross-implementation cases failed"
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    log_path.write_text(
        "\n".join(
            f"[{step.get('workdir')}] {step['args']} exit={step['exit_code']}\n"
            f"stdout:\n{step['stdout']}stderr:\n{step['stderr']}"
            for step in receipt["steps"]
        ),
        encoding="utf-8",
    )
    summary = {
        "cases": [{k: entry[k] for k in ("id", "outcome")} for entry in receipt["cases"]],
        "outcome": receipt["outcome"],
    }
    print(json.dumps(summary, indent=2, ensure_ascii=False))
    return 0 if receipt["outcome"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
