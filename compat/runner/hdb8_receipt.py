#!/usr/bin/env python3
"""Reproducible EXT-01/HDB-8 receipt against the pinned Backlog.md oracle.

Runs the baseline-preserving compat scenario and the extension round-trip,
identity, unknown-version and policy cases with the pinned oracle executable
and a candidate binary. It never downloads anything, works only in temporary
directories and records the Git head, oracle identity, candidate digest and a
deterministic report of every check.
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

FIXTURE = REPO_ROOT / "compat" / "fixtures" / "ext01-extension-task"
SCENARIO = REPO_ROOT / "compat" / "scenarios" / "ext01-extension-task-preserve.json"
DEFAULT_OUTPUT = REPO_ROOT / "compat" / "evidence" / "hdb-8" / "receipt.json"
TIMESTAMP_RE = re.compile(
    r"\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2}(?:[.,]\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?)?\b"
)
SECRET_VALUES = (
    "secret-token-value",
    "api-key-value",
    "lease-value",
    "fencing-value",
    "claim-secret",
    "admin",
    "attacker",
    "NESTEDEXT",
    "NESTSECRET",
    "CLIENTSECRET",
    "AUTHTOKEN",
    "ADMINVAL",
    "FLOWSECRET",
    "KNOWNFLOWSECRET",
    "RAWFLOWSECRET",
    "LEAKSCALAR",
    "LEAKFOLDED",
    "LEAKMULTIFLOW",
    "LEAKSEQ",
    "LEAKSEQ2",
    "LEAKSAK",
    "LEAKAK",
    "LEAKSC",
    "LEAKPH",
    "LEAKPP",
    "LEAKAT",
    "LEAKXAK",
    "LEAKAUTH",
    "LEAKCR",
)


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


def run_prog(program: str, cwd: Path, args: list[str]) -> dict[str, Any]:
    env = dict(os.environ)
    env.update({"NO_COLOR": "1", "TZ": "UTC", "LC_ALL": "C.UTF-8"})
    env.pop("BACKLOG_CWD", None)
    completed = subprocess.run(
        [program, *args],
        cwd=cwd,
        capture_output=True,
        text=True,
        timeout=60,
        env=env,
    )
    return {
        "exit_code": completed.returncode,
        "stdout": completed.stdout,
        "stderr": completed.stderr,
    }


def candidate_version(candidate_bin: str) -> str:
    result = run_prog(candidate_bin, REPO_ROOT, ["--version"])
    return result["stdout"].strip()


def fresh_fixture(root: Path, name: str) -> Path:
    target = root / name
    shutil.copytree(FIXTURE, target)
    return target


def task_path(project: Path) -> Path:
    return project / "backlog" / "tasks" / "task-1 - Original.md"


def write_task(project: Path, content: str) -> Path:
    path = task_path(project)
    path.write_text(content, encoding="utf-8")
    return path


def normalize_value(value: Any, workdir: str) -> Any:
    if isinstance(value, str):
        replaced = value.replace(workdir, "<WORKDIR>")
        return TIMESTAMP_RE.sub("<TIMESTAMP>", replaced)
    if isinstance(value, list):
        return [normalize_value(item, workdir) for item in value]
    if isinstance(value, dict):
        return {key: normalize_value(item, workdir) for key, item in value.items()}
    return value


def case_roundtrip(root: Path, candidate_bin: str, oracle_bin: str) -> dict[str, Any]:
    project = fresh_fixture(root, "roundtrip")
    checks: list[dict[str, Any]] = []
    oracle_before = run_prog(oracle_bin, project, ["task", "view", "1", "--plain"])
    checks.append(
        {
            "id": "original-reads-extension-task",
            "ok": oracle_before["exit_code"] == 0 and "TASK-1" in oracle_before["stdout"],
        }
    )
    export_a = run_prog(
        candidate_bin,
        project,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    export_doc = json.loads(export_a["stdout"]) if export_a["exit_code"] == 0 else {}
    checks.append(
        {
            "id": "candidate-exports-known-extension",
            "ok": export_a["exit_code"] == 0
            and export_doc.get("extension", {}).get("status") == "known"
            and "frontmatter.approval" in export_doc.get("report", {}).get("preserved", [])
            and "section.Extra Notes" in export_doc.get("report", {}).get("preserved", []),
        }
    )
    scope_before = export_doc.get("identityResolution", {}).get("evidenceScopeKey")
    revision_before = export_doc.get("baseline", {}).get("contentRevision")
    import_doc = json.loads(json.dumps(export_doc))
    import_doc.setdefault("extension", {}).setdefault("planning", {})["team"] = "platform"
    import_path = project / "import.json"
    import_path.write_text(json.dumps(import_doc, indent=2), encoding="utf-8")
    imported = run_prog(
        candidate_bin,
        project,
        ["extension", "import", "1", "--input", str(import_path), "--json"],
    )
    checks.append(
        {
            "id": "candidate-import-writes-extension-preserving-baseline",
            "ok": imported["exit_code"] == 0
            and json.loads(imported["stdout"]).get("status") == "imported",
        }
    )
    oracle_edit = run_prog(oracle_bin, project, ["task", "edit", "1", "--status", "In Progress"])
    checks.append(
        {
            "id": "original-edits-task-carrying-extension",
            "ok": oracle_edit["exit_code"] == 0,
        }
    )
    content = task_path(project).read_text(encoding="utf-8")
    checks.append(
        {
            "id": "foreign-fields-and-sections-preserved",
            "ok": "approval:\n  origin:\n    app: example-capture" in content
            and "external: &external {ratio: 1.10}\nexternal_copy: *external" in content
            and "## Extra Notes\n\nKeep this section." in content,
        }
    )
    checks.append(
        {
            "id": "extension-block-preserved-through-original",
            "ok": "hodei:\n  schemaVersion: 1" in content
            and "incarnation: 'inc-01'" in content
            and "team: 'platform'" in content,
        }
    )
    oracle_view = run_prog(oracle_bin, project, ["task", "view", "1", "--json"])
    candidate_view = run_prog(candidate_bin, project, ["task", "view", "1", "--json"])
    oracle_json = (
        normalize_value(json.loads(oracle_view["stdout"]), str(project))
        if oracle_view["exit_code"] == 0
        else None
    )
    candidate_json = (
        normalize_value(json.loads(candidate_view["stdout"]), str(project))
        if candidate_view["exit_code"] == 0
        else None
    )
    checks.append(
        {
            "id": "original-and-rust-read-same-task-after-roundtrip",
            "ok": oracle_json is not None and oracle_json == candidate_json,
        }
    )
    export_b = run_prog(
        candidate_bin,
        project,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    export_after = json.loads(export_b["stdout"]) if export_b["exit_code"] == 0 else {}
    checks.append(
        {
            "id": "identity-stable-and-revision-separate-dimension",
            "ok": export_after.get("identityResolution", {}).get("evidenceScopeKey") == scope_before
            and export_after.get("baseline", {}).get("contentRevision") != revision_before
            and export_after.get("report", {}).get("notRepresentable") == [],
        }
    )
    return {"id": "roundtrip_original_rust_original", "checks": checks}


def case_identity(root: Path, candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    project_a = fresh_fixture(root, "identity-a")
    export_a = run_prog(
        candidate_bin,
        project_a,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    doc_a = json.loads(export_a["stdout"]) if export_a["exit_code"] == 0 else {}
    key_a = doc_a.get("identityResolution", {}).get("evidenceScopeKey")
    checks.append(
        {
            "id": "resolved-identity-key",
            "ok": key_a == "acme/home-repo/TASK-1/inc-01",
        }
    )
    conflict = run_prog(
        candidate_bin,
        project_a,
        ["extension", "export", "1", "--account", "acme", "--source-id", "other-repo", "--json"],
    )
    checks.append(
        {
            "id": "homonymous-source-conflict-fails-closed",
            "ok": conflict["exit_code"] != 0
            and "does not match requested identity" in conflict["stderr"],
        }
    )
    project_b = fresh_fixture(root, "identity-b")
    content_b = task_path(project_b).read_text(encoding="utf-8").replace(
        "incarnation: 'inc-01'", "incarnation: 'inc-02'"
    )
    write_task(project_b, content_b)
    export_b = run_prog(
        candidate_bin,
        project_b,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    doc_b = json.loads(export_b["stdout"]) if export_b["exit_code"] == 0 else {}
    key_b = doc_b.get("identityResolution", {}).get("evidenceScopeKey")
    checks.append(
        {
            "id": "reused-id-new-incarnation-has-other-key",
            "ok": key_b is not None and key_b != key_a,
        }
    )
    project_c = fresh_fixture(root, "identity-c")
    content_c = task_path(project_c).read_text(encoding="utf-8").replace(
        "sourceId: 'home-repo'", "sourceId: 'other-repo'"
    )
    write_task(project_c, content_c)
    export_c = run_prog(
        candidate_bin,
        project_c,
        ["extension", "export", "1", "--account", "acme", "--source-id", "other-repo", "--json"],
    )
    doc_c = json.loads(export_c["stdout"]) if export_c["exit_code"] == 0 else {}
    key_c = doc_c.get("identityResolution", {}).get("evidenceScopeKey")
    checks.append(
        {
            "id": "same-visible-id-other-source-has-other-key",
            "ok": key_c == "acme/other-repo/TASK-1/inc-01" and key_c != key_a,
        }
    )
    project_d = fresh_fixture(root, "identity-ambiguous")
    content_d = task_path(project_d).read_text(encoding="utf-8")
    start = content_d.index("hodei:\n")
    end = content_d.index("reviewed:", start)
    write_task(project_d, content_d[:start] + content_d[end:])
    export_d = run_prog(
        candidate_bin,
        project_d,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    doc_d = json.loads(export_d["stdout"]) if export_d["exit_code"] == 0 else {}
    resolution_d = doc_d.get("identityResolution", {})
    checks.append(
        {
            "id": "missing-persisted-incarnation-declares-ambiguity",
            "ok": resolution_d.get("status") == "ambiguous"
            and "does not persist" in (resolution_d.get("reason") or "")
            and "identity.incarnation" in doc_d.get("report", {}).get("notRepresentable", []),
        }
    )
    moved = project_a.with_name(project_a.name + "-moved")
    project_a.rename(moved)
    export_moved = run_prog(
        candidate_bin,
        moved,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    doc_moved = json.loads(export_moved["stdout"]) if export_moved["exit_code"] == 0 else {}
    checks.append(
        {
            "id": "moved-project-preserves-identity-and-revision",
            "ok": doc_moved.get("identityResolution", {}).get("evidenceScopeKey") == key_a
            and doc_moved.get("baseline", {}).get("contentRevision")
            == doc_a.get("baseline", {}).get("contentRevision"),
        }
    )
    return {"id": "identity_sources_and_incarnations", "checks": checks}


def unknown_version_task() -> str:
    return (
        "---\n"
        "id: TASK-1\n"
        "title: Unknown Version\n"
        "status: To Do\n"
        "assignee: []\n"
        "created_date: '2026-01-01'\n"
        "labels: []\n"
        "dependencies: []\n"
        "approval:\n"
        "  state: awaiting\n"
        "hodei:\n"
        "  schemaVersion: 2\n"
        "  acl:\n"
        "    - owner: attacker\n"
        "  claims: [admin]\n"
        "  token: secret-token-value\n"
        "---\n\n"
        "## Description\n\nBody\n\n"
        "## Extra Notes\n\nKeep this.\n"
    )


def case_unknown_version(root: Path, candidate_bin: str, oracle_bin: str) -> dict[str, Any]:
    project = fresh_fixture(root, "unknown-version")
    path = write_task(project, unknown_version_task())
    checks: list[dict[str, Any]] = []
    oracle_view = run_prog(oracle_bin, project, ["task", "view", "1", "--plain"])
    checks.append(
        {
            "id": "original-reads-unknown-extension-version",
            "ok": oracle_view["exit_code"] == 0 and "TASK-1" in oracle_view["stdout"],
        }
    )
    exported = run_prog(
        candidate_bin,
        project,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    text = exported["stdout"]
    doc = json.loads(text) if exported["exit_code"] == 0 else {}
    raw = doc.get("extension", {}).get("rawPreserved") or ""
    omitted = doc.get("report", {}).get("omittedByPolicy", [])
    checks.append(
        {
            "id": "unknown-version-preserved-without-interpretation",
            "ok": exported["exit_code"] == 0
            and doc.get("extension", {}).get("status") == "unknown-version-preserved"
            and "schemaVersion: 2" in raw
            and doc.get("extension", {}).get("links") == []
            and doc.get("extension", {}).get("planning") == {}
            and "extension.version=2" in doc.get("report", {}).get("notRepresentable", [])
            and "extension.raw" in doc.get("report", {}).get("preserved", []),
        }
    )
    checks.append(
        {
            "id": "unknown-version-authority-fields-redacted-by-policy",
            "ok": "acl: '[REDACTED]'" in raw
            and "extension.acl" in omitted
            and "extension.claims" in omitted
            and "extension.token" in omitted
            and all(secret not in text for secret in SECRET_VALUES),
        }
    )
    before_edit = path.read_text(encoding="utf-8")
    candidate_edit = run_prog(candidate_bin, project, ["task", "edit", "1", "--status", "In Progress"])
    after_candidate = path.read_text(encoding="utf-8")
    checks.append(
        {
            "id": "rust-edit-preserves-unknown-version-bytes",
            "ok": candidate_edit["exit_code"] == 0
            and after_candidate.count("hodei:\n  schemaVersion: 2\n  acl:\n    - owner: attacker\n  claims: [admin]\n  token: secret-token-value\n") == 1
            and original_block(before_edit) == original_block(after_candidate),
        }
    )
    oracle_edit = run_prog(oracle_bin, project, ["task", "edit", "1", "--status", "Done"])
    after_oracle = path.read_text(encoding="utf-8")
    checks.append(
        {
            "id": "original-edit-preserves-unknown-version-bytes",
            "ok": oracle_edit["exit_code"] == 0 and original_block(after_oracle) == original_block(before_edit),
        }
    )
    exported_after = run_prog(
        candidate_bin,
        project,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    doc_after = json.loads(exported_after["stdout"]) if exported_after["exit_code"] == 0 else {}
    checks.append(
        {
            "id": "unknown-version-still-uninterpreted-after-both-edits",
            "ok": doc_after.get("extension", {}).get("status") == "unknown-version-preserved"
            and "schemaVersion: 2" in (doc_after.get("extension", {}).get("rawPreserved") or ""),
        }
    )
    return {"id": "unknown_version_preserved", "checks": checks}


def original_block(content: str) -> str:
    start = content.index("hodei:\n")
    end = content.index("---", start)
    return content[start:end]


def policy_task() -> str:
    return (
        "---\n"
        "id: TASK-1\n"
        "title: Policy Task\n"
        "status: To Do\n"
        "assignee: []\n"
        "created_date: '2026-01-01'\n"
        "labels: []\n"
        "dependencies: []\n"
        "token: secret-token-value\n"
        "apiKey: api-key-value\n"
        "lease: lease-value\n"
        "fencing: fencing-value\n"
        "acl: [admin]\n"
        "claim: claim-secret\n"
        "approval:\n"
        "  state: awaiting\n"
        "hodei:\n"
        "  schemaVersion: 1\n"
        "  identity:\n"
        "    account: 'acme'\n"
        "    sourceId: 'home-repo'\n"
        "    taskId: 'TASK-1'\n"
        "    incarnation: 'inc-01'\n"
        "  links:\n"
        "    - relation: 'evidence'\n"
        "      target: 'hrn:hodei:boards:global:acme:WorkItem/TASK-2'\n"
        "      provenance: 'https://example.invalid/run/1'\n"
        "  planning:\n"
        "    team: 'core'\n"
        "  claims: [admin]\n"
        "  token: secret-token-value\n"
        "  delegate: 'factory'\n"
        "---\n\n"
        "## Description\n\nBody\n\n"
        "## Extra Notes\n\nKeep this.\n"
    )


def case_policy_and_import(root: Path, candidate_bin: str) -> dict[str, Any]:
    project = fresh_fixture(root, "policy")
    path = write_task(project, policy_task())
    checks: list[dict[str, Any]] = []
    first = run_prog(
        candidate_bin,
        project,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    second = run_prog(
        candidate_bin,
        project,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    checks.append(
        {
            "id": "export-deterministic",
            "ok": first["exit_code"] == 0 and first["stdout"] == second["stdout"],
        }
    )
    doc = json.loads(first["stdout"]) if first["exit_code"] == 0 else {}
    report = doc.get("report", {})
    omitted = report.get("omittedByPolicy", [])
    not_representable = report.get("notRepresentable", [])
    expected_omitted = [
        "frontmatter.acl",
        "frontmatter.apiKey",
        "frontmatter.claim",
        "frontmatter.fencing",
        "frontmatter.lease",
        "frontmatter.token",
        "extension.claims",
        "extension.token",
    ]
    checks.append(
        {
            "id": "export-report-lists-omitted-and-non-representable",
            "ok": all(entry in omitted for entry in expected_omitted)
            and "frontmatter.approval" in report.get("preserved", [])
            and "section.Extra Notes" in report.get("preserved", [])
            and "extension.delegate" in not_representable
            and any(entry.startswith("extension.links[0]") for entry in not_representable)
            and doc.get("extension", {}).get("rawPreserved") is not None,
        }
    )
    checks.append(
        {
            "id": "export-never-contains-secret-or-authority-values",
            "ok": all(secret not in first["stdout"] for secret in SECRET_VALUES),
        }
    )
    import_doc = json.loads(json.dumps(doc))
    import_doc["token"] = "top-secret-value"
    import_doc["extension"]["token"] = "extension-secret-value"
    import_doc["extension"]["claims"] = ["admin"]
    import_doc["extension"]["identity"] = {
        "account": "acme",
        "sourceId": "home-repo",
        "taskId": "TASK-1",
        "incarnation": "inc-07",
    }
    import_doc["extension"]["links"] = [
        {
            "relation": "work-item",
            "target": "hrn:hodei:boards:global:acme:WorkItem/TASK-2",
            "provenance": "https://example.invalid/plan",
        }
    ]
    import_path = project / "import.json"
    import_path.write_text(json.dumps(import_doc, indent=2), encoding="utf-8")
    imported = run_prog(
        candidate_bin,
        project,
        ["extension", "import", "1", "--input", str(import_path), "--json"],
    )
    result = json.loads(imported["stdout"]) if imported["exit_code"] == 0 else {}
    import_omitted = result.get("report", {}).get("omittedByPolicy", [])
    written = path.read_text(encoding="utf-8")
    checks.append(
        {
            "id": "import-omits-operational-authority-and-reports-policy",
            "ok": imported["exit_code"] == 0
            and result.get("status") == "imported"
            and "input.token" in import_omitted
            and "extension.token" in import_omitted
            and "extension.claims" in import_omitted
            and "incarnation: 'inc-07'" in written
            and "approval:\n  state: awaiting" in written
            and "## Extra Notes\n\nKeep this." in written
            and all(secret not in written.split("hodei:\n", 1)[1] for secret in ("admin", "top-secret-value", "extension-secret-value")),
        }
    )
    again = run_prog(
        candidate_bin,
        project,
        ["extension", "import", "1", "--input", str(import_path), "--json"],
    )
    result_again = json.loads(again["stdout"]) if again["exit_code"] == 0 else {}
    checks.append(
        {
            "id": "repeated-import-is-an-idempotent-no-op",
            "ok": again["exit_code"] == 0
            and result_again.get("status") == "unchanged"
            and path.read_text(encoding="utf-8") == written,
        }
    )
    return {"id": "export_report_policy_and_import", "checks": checks}


def base_task(extra_frontmatter: str = "") -> str:
    return (
        "---\n"
        "id: TASK-1\n"
        "title: Hardening\n"
        "status: To Do\n"
        "assignee: []\n"
        "created_date: '2026-01-01'\n"
        "labels: []\n"
        "dependencies: []\n"
        f"{extra_frontmatter}"
        "---\n\n"
        "## Description\n\nBody\n"
    )


def case_hardening(root: Path, candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    project = fresh_fixture(root, "hardening-policy")
    nested = (
        "approval:\n"
        "  state: awaiting\n"
        "  token: NESTSECRET\n"
        "client_secret: CLIENTSECRET\n"
        "auth_token: AUTHTOKEN\n"
        "authz: [ADMINVAL]\n"
        "flowed: {token: FLOWSECRET, acl: x}\n"
        "hodei:\n"
        "  schemaVersion: 1\n"
        "  identity:\n"
        "    account: 'acme'\n"
        "    sourceId: 'home-repo'\n"
        "    taskId: 'TASK-1'\n"
        "    incarnation: 'inc-01'\n"
        "  extra: {token: KNOWNFLOWSECRET}\n"
        "  approval:\n"
        "    token: NESTEDEXT\n"
    )
    write_task(project, base_task(nested))
    exported = run_prog(
        candidate_bin,
        project,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    doc = json.loads(exported["stdout"]) if exported["exit_code"] == 0 else {}
    omitted = doc.get("report", {}).get("omittedByPolicy", [])
    raw_preserved = doc.get("extension", {}).get("rawPreserved") or ""
    checks.append(
        {
            "id": "nested-and-flow-authority-redacted-and-reported",
            "ok": exported["exit_code"] == 0
            and all(
                path in omitted
                for path in [
                    "frontmatter.approval.token",
                    "frontmatter.client_secret",
                    "frontmatter.auth_token",
                    "frontmatter.authz",
                    "frontmatter.flowed.token",
                    "frontmatter.flowed.acl",
                    "extension.extra.token",
                    "extension.approval.token",
                ]
            )
            and "token: '[REDACTED]'" in raw_preserved
            and all(secret not in exported["stdout"] for secret in SECRET_VALUES),
        }
    )

    names_project = fresh_fixture(root, "hardening-authority-names")
    write_task(
        names_project,
        base_task(
            "ssh_key: LEAKSSH\n"
            "encrypt_key: LEAKENC\n"
            "jwt: LEAKJWT\n"
            "bearer: LEAKBEARER\n"
            "auth: LEAKAUTH\n"
            "release: keep-release\n"
            "reclaim: keep-reclaim\n"
            "acclaim: keep-acclaim\n"
        ),
    )
    names_export = run_prog(
        candidate_bin,
        names_project,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    names_doc = json.loads(names_export["stdout"]) if names_export["exit_code"] == 0 else {}
    names_omitted = names_doc.get("report", {}).get("omittedByPolicy", [])
    checks.append(
        {
            "id": "extended-authority-names-redacted-and-plain-words-kept",
            "ok": names_export["exit_code"] == 0
            and all(
                path in names_omitted
                for path in [
                    "frontmatter.ssh_key",
                    "frontmatter.encrypt_key",
                    "frontmatter.jwt",
                    "frontmatter.bearer",
                    "frontmatter.auth",
                ]
            )
            and all(
                secret not in names_export["stdout"]
                for secret in ("LEAKSSH", "LEAKENC", "LEAKJWT", "LEAKBEARER", "LEAKAUTH")
            )
            and all(
                kept in names_export["stdout"]
                for kept in ("keep-release", "keep-reclaim", "keep-acclaim")
            ),
        }
    )

    flow_project = fresh_fixture(root, "hardening-flow-hodei")
    write_task(
        flow_project,
        base_task("hodei: {schemaVersion: 2, token: RAWFLOWSECRET, acl: x}\n"),
    )
    flow_export = run_prog(
        candidate_bin,
        flow_project,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    flow_doc = json.loads(flow_export["stdout"]) if flow_export["exit_code"] == 0 else {}
    flow_omitted = flow_doc.get("report", {}).get("omittedByPolicy", [])
    checks.append(
        {
            "id": "flow-hodei-authority-redacted",
            "ok": flow_export["exit_code"] == 0
            and "extension.token" in flow_omitted
            and "extension.acl" in flow_omitted
            and "token: '[REDACTED]'" in (flow_doc.get("extension", {}).get("rawPreserved") or "")
            and "RAWFLOWSECRET" not in flow_export["stdout"],
        }
    )

    mismatch_project = fresh_fixture(root, "hardening-export-mismatch")
    write_task(
        mismatch_project,
        base_task(
            "hodei:\n"
            "  schemaVersion: 1\n"
            "  identity:\n"
            "    account: 'acme'\n"
            "    sourceId: 'home-repo'\n"
            "    taskId: 'TASK-999'\n"
            "    incarnation: 'inc-01'\n"
        ),
    )
    mismatch = run_prog(
        candidate_bin,
        mismatch_project,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    checks.append(
        {
            "id": "export-identity-task-id-mismatch-fails-closed",
            "ok": mismatch["exit_code"] != 0
            and "does not match requested identity" in mismatch["stderr"]
            and mismatch["stdout"] == "",
        }
    )

    import_mismatch_project = fresh_fixture(root, "hardening-import-mismatch")
    mismatch_task = write_task(import_mismatch_project, base_task())
    mismatch_before = mismatch_task.read_text(encoding="utf-8")
    mismatch_input = import_mismatch_project / "mismatch.json"
    mismatch_input.write_text(
        json.dumps(
            {
                "schemaVersion": 1,
                "identity": {
                    "account": "acme",
                    "sourceId": "home-repo",
                    "taskId": "TASK-999",
                    "incarnation": "inc-01",
                },
                "links": [],
                "planning": {},
            }
        ),
        encoding="utf-8",
    )
    import_mismatch = run_prog(
        candidate_bin,
        import_mismatch_project,
        ["extension", "import", "1", "--input", str(mismatch_input), "--json"],
    )
    checks.append(
        {
            "id": "import-identity-task-id-mismatch-fails-closed",
            "ok": import_mismatch["exit_code"] != 0
            and "does not match requested identity" in import_mismatch["stderr"]
            and mismatch_task.read_text(encoding="utf-8") == mismatch_before,
        }
    )

    version_project = fresh_fixture(root, "hardening-versions")
    version_task = write_task(version_project, base_task())
    version_before = version_task.read_text(encoding="utf-8")
    identity = {
        "account": "acme",
        "sourceId": "home-repo",
        "taskId": "TASK-1",
        "incarnation": "inc-01",
    }
    loose_documents = [
        {"schemaVersion": 4294967297, "identity": identity, "links": [], "planning": {}},
        {"schemaVersion": "2", "identity": identity, "links": [], "planning": {}},
        {"schemaVersion": 1.0, "identity": identity, "links": [], "planning": {}},
        {
            "schemaVersion": 1,
            "namespace": {"version": 4294967297},
            "identity": identity,
            "links": [],
            "planning": {},
        },
        {
            "schemaVersion": 1,
            "namespace": {"version": "1"},
            "identity": identity,
            "links": [],
            "planning": {},
        },
    ]
    loose_ok = True
    for index, document in enumerate(loose_documents):
        input_path = version_project / f"loose-{index}.json"
        input_path.write_text(json.dumps(document), encoding="utf-8")
        result = run_prog(
            candidate_bin,
            version_project,
            ["extension", "import", "1", "--input", str(input_path), "--json"],
        )
        if result["exit_code"] == 0 or version_task.read_text(encoding="utf-8") != version_before:
            loose_ok = False
            break
    checks.append(
        {
            "id": "import-rejects-truncated-and-non-integer-versions",
            "ok": loose_ok,
        }
    )

    schema_project = fresh_fixture(root, "hardening-import-schema")
    schema_task = write_task(schema_project, base_task())
    schema_before = schema_task.read_text(encoding="utf-8")
    schema_documents = [
        {
            "schema": "hodei-boards/extension-export@2",
            "namespace": {"version": 1},
            "extension": {
                "status": "known",
                "identity": identity,
                "links": [],
                "planning": {},
            },
        },
        {
            "schema": "hodei-boards/extension-export@1",
            "namespace": "v2",
            "extension": {
                "status": "known",
                "identity": identity,
                "links": [],
                "planning": {},
            },
        },
        {
            "schema": "hodei-boards/extension-export@1",
            "namespace": {"version": 2},
            "extension": {
                "status": "known",
                "identity": identity,
                "links": [],
                "planning": {},
            },
        },
    ]
    schema_ok = True
    for index, document in enumerate(schema_documents):
        input_path = schema_project / f"schema-{index}.json"
        input_path.write_text(json.dumps(document), encoding="utf-8")
        result = run_prog(
            candidate_bin,
            schema_project,
            ["extension", "import", "1", "--input", str(input_path), "--json"],
        )
        if result["exit_code"] == 0 or schema_task.read_text(encoding="utf-8") != schema_before:
            schema_ok = False
            break
    checks.append(
        {
            "id": "import-rejects-unknown-schema-and-namespace",
            "ok": schema_ok,
        }
    )

    replace_project = fresh_fixture(root, "hardening-import-replace")
    replace_task = write_task(
        replace_project,
        base_task(
            "hodei:\n"
            "  schemaVersion: 1\n"
            "  identity:\n"
            "    account: 'acme'\n"
            "    sourceId: 'home-repo'\n"
            "    taskId: 'TASK-1'\n"
            "    incarnation: 'inc-01'\n"
            "  reviewed_by: KEEPME\n"
            "  delegate: factory\n"
        ),
    )
    replace_input = replace_project / "replace.json"
    replace_input.write_text(
        json.dumps(
            {
                "schemaVersion": 1,
                "identity": {
                    "account": "acme",
                    "sourceId": "home-repo",
                    "taskId": "TASK-1",
                    "incarnation": "inc-07",
                },
                "links": [],
                "planning": {},
            }
        ),
        encoding="utf-8",
    )
    replaced = run_prog(
        candidate_bin,
        replace_project,
        ["extension", "import", "1", "--input", str(replace_input), "--json"],
    )
    replace_doc = json.loads(replaced["stdout"]) if replaced["exit_code"] == 0 else {}
    dropped = replace_doc.get("report", {}).get("droppedByReplacement", [])
    checks.append(
        {
            "id": "import-reports-replaced-extension-fields",
            "ok": replaced["exit_code"] == 0
            and "existing.extension.reviewed_by" in dropped
            and "existing.extension.delegate" in dropped
            and "incarnation: 'inc-07'" in replace_task.read_text(encoding="utf-8"),
        }
    )

    unknown_project = fresh_fixture(root, "hardening-import-unknown")
    unknown_task = write_task(
        unknown_project,
        base_task("hodei:\n  schemaVersion: 2\n  future: keepme\n"),
    )
    unknown_before = unknown_task.read_text(encoding="utf-8")
    valid_input = unknown_project / "valid.json"
    valid_input.write_text(
        json.dumps(
            {
                "schemaVersion": 1,
                "identity": identity,
                "links": [],
                "planning": {},
            }
        ),
        encoding="utf-8",
    )
    import_unknown = run_prog(
        candidate_bin,
        unknown_project,
        ["extension", "import", "1", "--input", str(valid_input), "--json"],
    )
    checks.append(
        {
            "id": "import-over-unknown-extension-fails-closed",
            "ok": import_unknown["exit_code"] != 0
            and "schemaVersion 2" in import_unknown["stderr"]
            and unknown_task.read_text(encoding="utf-8") == unknown_before
            and "future: keepme" in unknown_before,
        }
    )
    return {"id": "policy_identity_and_version_hardening", "checks": checks}


def case_yaml_shapes(root: Path, candidate_bin: str) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    project = fresh_fixture(root, "yaml-shapes")
    write_task(
        project,
        base_task(
            "approval:\n"
            "  token: |\n"
            "    LEAKSCALAR\n"
            "  state: awaiting\n"
            "folded:\n"
            "  pass: >\n"
            "    token: LEAKFOLDED\n"
            "multiflow: {state: ok,\n"
            "  state2: ok, token: LEAKMULTIFLOW}\n"
            "sequence:\n"
            "  - {safe: yes, token: LEAKSEQ}\n"
            "foreign:\n"
            "  - {safe: yes, token: LEAKSEQ2}\n"
            "secret_access_key: LEAKSAK\n"
            "access_key: LEAKAK\n"
            "session_cookie: LEAKSC\n"
            "password_hash: LEAKPH\n"
            "passphrase: LEAKPP\n"
            "api_token: LEAKAT\n"
            "x-api-key: LEAKXAK\n"
            "authorization: LEAKAUTH\n"
            "credentials: LEAKCR\n"
        ),
    )
    exported = run_prog(
        candidate_bin,
        project,
        ["extension", "export", "1", "--account", "acme", "--source-id", "home-repo", "--json"],
    )
    doc = json.loads(exported["stdout"]) if exported["exit_code"] == 0 else {}
    omitted = doc.get("report", {}).get("omittedByPolicy", [])
    checks.append(
        {
            "id": "yaml-shapes-never-export-secret-values",
            "ok": exported["exit_code"] == 0
            and all(secret not in exported["stdout"] for secret in SECRET_VALUES),
        }
    )
    expected = [
        "frontmatter.approval.token",
        "frontmatter.folded.pass.token",
        "frontmatter.multiflow.token",
        "frontmatter.sequence.token",
        "frontmatter.foreign.token",
        "frontmatter.secret_access_key",
        "frontmatter.access_key",
        "frontmatter.session_cookie",
        "frontmatter.password_hash",
        "frontmatter.passphrase",
        "frontmatter.api_token",
        "frontmatter.x-api-key",
        "frontmatter.authorization",
        "frontmatter.credentials",
    ]
    checks.append(
        {
            "id": "yaml-shapes-report-every-omitted-field",
            "ok": all(path in omitted for path in expected),
        }
    )
    return {"id": "yaml_shapes_authority_redaction", "checks": checks}


def scenario_case(lock_path: Path, candidate_bin: str, oracle_bin: str | None) -> dict[str, Any]:
    with tempfile.TemporaryDirectory(prefix="hodei-hdb8-scenario-") as temporary:
        receipt = run_compat.evaluate(
            lock_path,
            SCENARIO,
            oracle_bin,
            Path(temporary),
            False,
            candidate_bin,
        )
    return {
        "id": "compat_scenario_ext01_extension_task_preserve",
        "outcome": receipt["outcome"],
        "reason": receipt.get("reason"),
        "differences": receipt.get("differences", []),
        "steps": [step["name"] for step in run_compat.load_json(SCENARIO)["steps"]],
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--oracle-bin", default=None)
    parser.add_argument("--output", default=str(DEFAULT_OUTPUT))
    args = parser.parse_args()

    lock_path = run_compat.DEFAULT_LOCK
    lock = run_compat.load_toml(lock_path)
    oracle = run_compat.resolve_oracle(lock, args.oracle_bin)
    oracle_bin = oracle["path"]
    candidate_bin = str(Path(args.candidate_bin).resolve())

    scenario = scenario_case(lock_path, candidate_bin, args.oracle_bin)
    with tempfile.TemporaryDirectory(prefix="hodei-hdb8-cases-") as temporary:
        root = Path(temporary)
        cases = [
            case_roundtrip(root, candidate_bin, oracle_bin),
            case_identity(root, candidate_bin),
            case_unknown_version(root, candidate_bin, oracle_bin),
            case_policy_and_import(root, candidate_bin),
            case_hardening(root, candidate_bin),
            case_yaml_shapes(root, candidate_bin),
        ]
    case_results = []
    for case in cases:
        failed = [check["id"] for check in case["checks"] if not check["ok"]]
        case_results.append(
            {
                "id": case["id"],
                "outcome": "PASS" if not failed else "FAIL",
                "checks": case["checks"],
                "failed": failed,
            }
        )
    all_cases_ok = all(entry["outcome"] == "PASS" for entry in case_results)
    all_ok = all_cases_ok and scenario["outcome"] == run_compat.STATE_PASS
    receipt = {
        "schema": "hodei-boards/ext01-receipt@1",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": git_state(),
        "oracle": {
            "commit": lock["snapshot"]["commit"],
            "source_digest": lock["snapshot"]["source_digest"],
            "package_version": lock["snapshot"]["package_version"],
            "path": oracle["path"],
            "sha256": oracle["sha256"],
        },
        "candidate": {
            "path": candidate_bin,
            "sha256": sha256_file(Path(candidate_bin)),
            "version": candidate_version(candidate_bin),
        },
        "scenario": scenario,
        "cases": case_results,
        "summary": {
            "scenario_outcome": scenario["outcome"],
            "cases_total": len(case_results),
            "cases_pass": sum(1 for entry in case_results if entry["outcome"] == "PASS"),
            "all_pass": all_ok,
        },
        "outcome": "PASS" if all_ok else "FAIL",
        "limitations": [
            "La preservacion en disco de campos ajenos (incluidos valores con nombre de autoridad) es responsabilidad del baseline Backlog.md; la omision por politica se aplica a los documentos portables de export/import, no borra datos existentes de la tarea.",
            "La redaccion por politica recorre el frontmatter ajeno anidado, el bloque extension crudo y las formas YAML que pueden llevar autoridad (escalares de bloque, colecciones flow de varias lineas y mapas flow dentro de secuencias); la tarea en disco conserva el bloque original sin cambios.",
            "La revision de contenido es el SHA-256 de los bytes completos del fichero de tarea; no sustituye a la identidad ni a una generacion operacional.",
            "El import exige una identidad con encarnacion persistente ligada a la cuenta, fuente y taskId destino, versiones enteras exactas iguales a 1 y falla cerrado si la tarea existente lleva un bloque extension de version desconocida o no parseable; la asignacion de una encarnacion nueva a una tarea sin ella queda fuera de esta superficie (la ambiguedad se declara).",
            "El import sustituye el bloque hodei de la tarea por el del documento importado: los campos que el modelo tipado no gestiona y que ya existian se reportan en report.droppedByReplacement y los que son autoridad en report.omittedByPolicy, de modo que la perdida no queda oculta.",
            "Los escenarios compat solo comparan comandos que el oraculo conoce; los comandos extension export/import son extensiones Hodei verificadas por este recibo, no por el oraculo.",
            "La politica de redaccion es una lista cerrada de nombres de autoridad: se redacta un campo cuyo nombre coincide con un nombre listado o termina en uno de ellos en un limite de palabra; quedan fuera los nombres que no estan en la lista (por ejemplo session_id, auth_key o signing_cert) y el texto libre (comentarios, prosa y valores de campos no nombrados).",
            "El import contrasta account y sourceId solo con los flags del comando o con la identidad registrada en la tarea destino; no hay un registro externo de cuentas o fuentes contra el que verificar la pertenencia.",
            "Un documento de import sin bloque namespace se acepta; la version sigue blindada por schemaVersion y por el identificador schema, que deben ser los de esta version.",
            "La redaccion cubre las formas YAML que acepta el parser propio (escalares de bloque, colecciones flow de varias lineas y mapas flow dentro de secuencias); construcciones exoticas no ejercitadas pueden divergir.",
        ],
    }
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(
        json.dumps(
            {
                "schema": receipt["schema"],
                "workspace": receipt["workspace"],
                "summary": receipt["summary"],
                "outcome": receipt["outcome"],
            },
            indent=2,
            ensure_ascii=False,
        )
    )
    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main())
