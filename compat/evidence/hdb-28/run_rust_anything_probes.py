#!/usr/bin/env python3
"""rust-anything scope probes for HDB-28 (AC8).

The candidate is an independent Rust binary that was not created with the
rust-anything scaffold, so `app lift`/`front-door` do not apply. This probe
records the pinned tool identity, the absence of a rust-anything scaffold
(rust/app, rust/app-cases) in the candidate, and the help-scoped verdicts
for gate/drift/obligations. PAR-01 derived artifacts (analyze/obligations
over the pinned oracle) are cited, not regenerated: the baseline is never
moved to hide a failure, and no waiver/binding/tolerance is introduced.

  python3 compat/evidence/hdb-28/run_rust_anything_probes.py --repo-root .
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path

RA_BINARY = Path(
    "/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards"
    "/lab/targets/ra-tool/release/rust-anything"
)
TOOL_COMMIT = "c77173a8d7ab8f6f4a7d6ea6ce8ea1abfae3ede9"


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run(args: list[str], cwd: Path) -> dict:
    proc = subprocess.run(args, cwd=str(cwd), capture_output=True, text=True, timeout=120)
    return {
        "argv": args,
        "exit_code": proc.returncode,
        "stdout_head": proc.stdout[:1200],
        "stderr_head": proc.stderr[:600],
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo-root", default=".")
    parser.add_argument("--out", default="compat/evidence/hdb-28/rust-anything-probes.json")
    ns = parser.parse_args()
    repo = Path(ns.repo_root).resolve()

    derived = json.loads((repo / "compat/parity/derived/derived-index.json").read_text())
    probes: dict = {
        "schema": "hodei-boards/hdb28-rust-anything-probes@1",
        "task": "HDB-28",
        "tool": {
            "commit": TOOL_COMMIT,
            "binary": str(RA_BINARY),
            "binary_sha256": sha256(RA_BINARY) if RA_BINARY.is_file() else None,
            "derived_index_binary_sha256": derived["tool"]["executable_sha256"],
            "version": run([str(RA_BINARY), "--version"], repo)["stdout_head"].strip(),
        },
        "candidate_scaffold": {
            "rust_app_exists": (repo / "rust/app").exists(),
            "rust_app_cases_exists": (repo / "rust/app-cases").exists(),
        },
        "derived_par01": {
            "analyze_summary": derived["analyze"]["summary"],
            "non_claims": derived["non_claims"],
            "raw_files": derived["provenance"]["raw_files"],
        },
        "scope": {},
    }

    version_json = run([str(RA_BINARY), "--version", "--json"], repo)
    try:
        parsed = json.loads(version_json["stdout_head"])
        probes["tool"]["schema_count"] = len(parsed.get("schemas", {}))
    except Exception:  # noqa: BLE001 - detail kept in raw probe below
        version_json["parse_error"] = "stdout_head truncated"
    probes["scope"]["version_json"] = version_json

    gate_help = run([str(RA_BINARY), "gate", "--help"], repo)
    probes["scope"]["gate"] = {
        **gate_help,
        "verdict": "NOT_APPLICABLE",
        "reason": (
            "gate checks a crate folder made by `bridge`; the candidate has no "
            "bridge crate and was not scaffolded by rust-anything. No waiver, "
            "binding or tolerance is recorded."
        ),
    }

    drift_help = run([str(RA_BINARY), "app", "drift", "--help"], repo)
    probes["scope"]["drift"] = {
        **drift_help,
        "verdict": "NOT_RUN",
        "reason": (
            "drift replays rust/app-cases recordings of original vs scaffolded port; "
            "the candidate has no rust/app-cases recording (independent binary), so "
            "there is no recording to drift against. Baseline untouched."
        ),
    }

    lift_help = run([str(RA_BINARY), "app", "lift", "--help"], repo)
    probes["scope"]["lift"] = {
        **lift_help,
        "verdict": "NOT_APPLICABLE",
        "reason": (
            "lift removes the fallback from a scaffolded rust/app; the candidate is "
            "already an independent Rust binary (fallback zero proven by the "
            "independence probe), so no lift is required or performed."
        ),
    }

    probes["scope"]["obligations"] = {
        "verdict": "CITED_NOT_RERUN",
        "reason": (
            "PAR-01 obligations over the pinned oracle are versioned in "
            "compat/parity/derived/obligations.json and summarized in derived-index.json; "
            "HDB-28 does not regenerate or waive them."
        ),
    }

    out = Path(ns.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(probes, indent=1, ensure_ascii=False) + "\n")
    print(json.dumps({
        "binary_sha256": probes["tool"]["binary_sha256"],
        "matches_derived": probes["tool"]["binary_sha256"] == probes["tool"]["derived_index_binary_sha256"],
        "gate": probes["scope"]["gate"]["verdict"],
        "drift": probes["scope"]["drift"]["verdict"],
        "lift": probes["scope"]["lift"]["verdict"],
    }))
    return 0


if __name__ == "__main__":
    sys.exit(main())
