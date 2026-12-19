#!/usr/bin/env python3
"""HDB-20 (PAR-14) receipt: served assets, browser journeys and visual diffs.

Reads compat/evidence/hdb-20/journeys.json (produced by
hdb20_browser_journeys.py), verifies that the embedded web bundle is byte
identical to what the pinned oracle serves, and writes receipt.json
attributed to the workspace HEAD, the candidate sha256/version and the
oracle lock. The tree dirtiness ignores compat/evidence/hdb-20/ itself so
the receipt can attribute the code HEAD it was generated from. Exit 0
only when every journey passes on the candidate, the served assets match
and no screenshot family is structural.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))

from hdb16_fixture import copy_fixture  # noqa: E402

DEFAULT_ORACLE = Path(
    "/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/"
    "oracle-bin/backlog-oracle-236629be"
)
# Since HDB-58 the embedded script is a rebuild of the pinned source (assignee fix,
# then the HDB-59 operability fixes, then the HDB-60 trash view and confirm dialog,
# then the HDB-61 coordination section:
# chunk-xptqq6s8.js); the pinned oracle still serves chunk-x36h4g4n.js, so a rerun now reports
# the divergence instead of byte identity (see assets/web/NOTICE.md).
ASSET_NAMES = [
    "index.html",
    "chunk-xptqq6s8.js",
    "chunk-t03whq8k.css",
    "favicon-nj6r3f8v.png",
]
EVIDENCE_PREFIX = "compat/evidence/hdb-20/"


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def git(*args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(REPO_ROOT), *args],
        capture_output=True,
        text=True,
        check=False,
    ).stdout.strip()


def workspace_state() -> dict[str, Any]:
    head = git("rev-parse", "HEAD")
    status = git("status", "--porcelain")
    dirty_lines = [
        line for line in status.splitlines() if line and EVIDENCE_PREFIX not in line
    ]
    return {"head": head, "dirty": bool(dirty_lines)}


def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def fetch(url: str) -> bytes:
    with urllib.request.urlopen(url, timeout=10) as response:
        return response.read()


def served_assets(binary: Path, oracle: bool, temp_root: Path) -> dict[str, Any]:
    fixture = REPO_ROOT / "compat" / "fixtures" / "hdb16-populated"
    project = temp_root / ("oracle" if oracle else "candidate")
    copy_fixture(fixture, project)
    port = free_port()
    address = f"http://127.0.0.1:{port}"
    args = [str(binary), "browser", "--port", str(port), "--host", "127.0.0.1"]
    if oracle:
        args += ["--no-open", "--non-interactive"]
    process = subprocess.Popen(
        args, cwd=project, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
    )
    try:
        deadline = time.time() + 30
        while time.time() < deadline:
            try:
                fetch(address + "/api/status")
                break
            except Exception:
                time.sleep(0.2)
        result: dict[str, Any] = {}
        for name in ASSET_NAMES:
            path = "/" if name == "index.html" else f"/{name}"
            body = fetch(address + path)
            result[name] = {"bytes": len(body), "sha256": sha256_bytes(body)}
        return result
    finally:
        import signal

        process.send_signal(signal.SIGINT)
        try:
            process.wait(timeout=5)
        except Exception:
            process.kill()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-bin", required=True)
    parser.add_argument("--oracle-bin", default=str(DEFAULT_ORACLE))
    parser.add_argument(
        "--journeys",
        default=str(REPO_ROOT / "compat/evidence/hdb-20/journeys.json"),
    )
    parser.add_argument(
        "--output",
        default=str(REPO_ROOT / "compat/evidence/hdb-20/receipt.json"),
    )
    args = parser.parse_args()

    candidate = Path(args.candidate_bin).resolve()
    oracle = Path(args.oracle_bin).resolve()
    journeys_path = Path(args.journeys)
    if not candidate.is_file() or not oracle.is_file() or not journeys_path.is_file():
        print(json.dumps({"outcome": "BLOCKED", "reason": "binary or journeys missing"}))
        return 1
    journeys = json.loads(journeys_path.read_text(encoding="utf-8"))

    assets_dir = REPO_ROOT / "crates/hodei-boards/assets/web"
    embedded = {
        name: {"bytes": (assets_dir / name).stat().st_size, "sha256": sha256_file(assets_dir / name)}
        for name in ASSET_NAMES
    }
    with tempfile.TemporaryDirectory(prefix="hdb20-receipt-") as temp:
        temp_root = Path(temp)
        oracle_served = served_assets(oracle, True, temp_root)
        candidate_served = served_assets(candidate, False, temp_root)

    assets_match = embedded == oracle_served == candidate_served
    version_out = subprocess.run(
        [str(candidate), "--version"], capture_output=True, text=True, check=False
    ).stdout.strip()
    structural = {
        name: diff
        for name, diff in (journeys.get("screenshot_diffs") or {}).items()
        if diff.get("classification") == "structural"
    }
    comparison = journeys.get("comparison") or {}
    candidate_steps = comparison.get("candidate_steps") or {}
    receipt: dict[str, Any] = {
        "schema": "hodei-boards/hdb20-receipt@1",
        "task": "HDB-20",
        "surface": "PAR-14",
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "workspace": workspace_state(),
        "candidate": {
            "binary": str(candidate),
            "version": version_out,
            "sha256": sha256_file(candidate),
        },
        "oracle_lock": (
            REPO_ROOT / "compat/oracle.lock"
        ).read_text(encoding="utf-8").strip().splitlines()[:6],
        "assets": {
            "embedded": embedded,
            "oracle_served": oracle_served,
            "candidate_served": candidate_served,
            "byte_identical": assets_match,
            "notice": "crates/hodei-boards/assets/web/NOTICE.md (MIT Backlog.md 2025 + OFL Geist)",
        },
        "journeys": {
            "file": "compat/evidence/hdb-20/journeys.json",
            "browser": journeys.get("browser"),
            "candidate_steps": candidate_steps,
            "oracle_steps": comparison.get("oracle_steps"),
            "step_status_matches": comparison.get("step_status_matches"),
            "candidate_all_pass": comparison.get("candidate_all_pass"),
            "external_request_hosts_candidate": (
                (journeys.get("servers") or {}).get("candidate", {}).get("external_request_hosts")
            ),
            "failed_responses_candidate_summary": sorted(
                {
                    f"{f.get('status')} {f.get('method')} {f.get('url')}"
                    for f in (journeys.get("servers") or {}).get("candidate", {}).get("failed_responses", [])
                }
            ),
        },
        "visual": {
            "families": journeys.get("screenshot_diffs"),
            "structural": structural,
            "thresholds": "identical=max_delta 0; antialiasing-or-timing<=0.5% pixels; structural above",
            "classified_note": "La region distinta verificada en las capturas es el pie de version v0.1.0 (candidato) frente a v1.57.4 (oraculo).",
        },
        "limitations": journeys.get("limitations"),
        "outcome": "PASS" if (assets_match and comparison.get("candidate_all_pass") and not structural) else "FAIL",
    }
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(receipt, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps({"outcome": receipt["outcome"], "assets_byte_identical": assets_match,
                      "candidate_all_pass": comparison.get("candidate_all_pass"),
                      "structural_families": sorted(structural)}, indent=2))
    return 0 if receipt["outcome"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
