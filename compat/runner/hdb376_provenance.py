#!/usr/bin/env python3
"""Provenance sidecars for the HDB-376 Backlog.md 2.x fixtures.

Each fixture directory under compat/fixtures/ has a sibling
`<fixture>.provenance.json` recording where it came from and a
deterministic tree digest. `--verify` (the default) recomputes the digest
from disk and fails when any fixture drifted; `--write` regenerates the
sidecars from the current tree.

Usage:
  python3 compat/runner/hdb376_provenance.py --verify
  python3 compat/runner/hdb376_provenance.py --write
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "compat" / "fixtures"

OFFICIAL_2X = {
    "name": "Backlog.md official npm distribution",
    "version": "2.0.0",
    "tag": "v2.0.0",
    "commit": "f205765ae432c179cf21d5c634beb1c513032941",
    "source_tarball": {
        "url": "https://codeload.github.com/MrLesk/Backlog.md/tar.gz/refs/tags/v2.0.0",
        "sha256": "ee983350e30ddd1c15505943e25787f425ffd8976b57df3285f6d2242846883c",
    },
    "npm_launcher_tarball": {
        "url": "https://registry.npmjs.org/backlog.md/-/backlog.md-2.0.0.tgz",
        "sha256": "ff33b445b93416549dd0ce4603dfd62852e3a8c1184b5b51ab594f660f2876ef",
    },
    "linux_x64_tarball": {
        "url": "https://registry.npmjs.org/backlog.md-linux-x64/-/backlog.md-linux-x64-2.0.0.tgz",
        "sha256": "dae59d737003dd4351fb6fd912c301cc46966cf7d0471e64db1481ad81565073",
    },
    "binary_sha256": "bbfb0070e9b4ca32a8d041b776c8b2d5ac713d2155b451cb6a6994508dd8a674",
}

ORACLE_1X = {
    "name": "Backlog.md oracle pinned by compat/oracle.lock",
    "version": "1.57.4",
    "commit": "236629be",
}

METADATA = {
    "hdb376-backlogmd-2x": {
        "description": (
            "Multiproject Backlog.md 2.0.0 workspace: root project plus two "
            "path mounts (./apps/storefront, ./services/billing). Generated "
            "with the official 2.0.0 binary: init, workspace add, task "
            "create with labels/milestone/references/modified_files, task "
            "ask/answer/promote-answer to a decision, decision create, doc "
            "create with labels, milestone add, task archive, and an "
            "interactive cleanup moving a Done task to completed/. The "
            "official groma/ bundle is copied verbatim from the v2.0.0 "
            "source tarball; it is preserved bytes, never authority."
        ),
        "generated_with": [OFFICIAL_2X],
        "observations": [
            "apps/storefront/backlog/tasks/task-1 - Add-product-filters.md",
            "backlog/decisions/Keep-Hodei-MCP-as-an-extension.md",
            "backlog/config.yml projects: [./apps/storefront, ./services/billing]",
            "groma/ bundle copied from official v2.0.0 source tarball",
        ],
    },
    "hdb376-backlogmd-1x-categories": {
        "description": (
            "Pre-migration 1.57.4 project whose config uses projects as "
            "task categories (Storefront, Billing), generated with the "
            "pinned 1.57.4 oracle and edited to keep comments and a "
            "custom_key; documents carry legacy tags and tasks carry "
            "project fields."
        ),
        "generated_with": [ORACLE_1X],
        "observations": [
            "backlog/config.yml projects: [Storefront, Billing]",
            "backlog/docs/doc-1 - Legacy-receipt-guide.md tags: [receipt, legacy]",
            "backlog/tasks/task-1..3 keep legacy project fields Storefront/Billing",
        ],
    },
    "hdb376-backlogmd-2x-migrated": {
        "description": (
            "Copy of hdb376-backlogmd-1x-categories after the official "
            "2.0.0 binary ran task list on it: categories migrated to "
            "config labels, task project fields migrated to labels, "
            "document tags migrated to labels, custom_key and comments "
            "preserved, AGENTS.md instruction block written."
        ),
        "generated_with": [ORACLE_1X, OFFICIAL_2X],
        "observations": [
            "backlog/config.yml labels: [Storefront, Billing]",
            "backlog/docs/doc-1 - Legacy-receipt-guide.md labels: [receipt, legacy]",
            "comments and custom_key preserved across the 2.0.0 migration",
        ],
    },
}


def tree_manifest(directory: Path) -> tuple[list[tuple[str, str]], str]:
    entries: list[tuple[str, str]] = []
    for path in sorted(p for p in directory.rglob("*") if p.is_file()):
        relative = path.relative_to(directory).as_posix()
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        entries.append((relative, digest))
    material = "".join(f"{digest}  {relative}\n" for relative, digest in entries)
    return entries, hashlib.sha256(material.encode("utf-8")).hexdigest()


def build_sidecar(name: str) -> dict:
    directory = FIXTURES / name
    entries, digest = tree_manifest(directory)
    meta = METADATA[name]
    return {
        "schema": 1,
        "task": "HDB-376",
        "fixture": name,
        "description": meta["description"],
        "generated_with": meta["generated_with"],
        "observations": meta["observations"],
        "tree": {
            "file_count": len(entries),
            "sha256": digest,
        },
        "verify": "python3 compat/runner/hdb376_provenance.py --verify",
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--write", action="store_true", help="Regenerate sidecars")
    group.add_argument("--verify", action="store_true", help="Verify sidecars (default)")
    parser.add_argument(
        "fixtures",
        nargs="*",
        default=sorted(METADATA),
        help="Fixture directory names under compat/fixtures",
    )
    args = parser.parse_args()
    failures: list[str] = []
    for name in args.fixtures:
        if name not in METADATA:
            failures.append(f"{name}: unknown fixture")
            continue
        directory = FIXTURES / name
        if not directory.is_dir():
            failures.append(f"{name}: fixture directory is missing")
            continue
        sidecar_path = FIXTURES / f"{name}.provenance.json"
        if args.write:
            sidecar_path.write_text(
                json.dumps(build_sidecar(name), indent=2, sort_keys=True) + "\n",
                encoding="utf-8",
            )
            print(f"wrote {sidecar_path.relative_to(ROOT)}")
            continue
        if not sidecar_path.is_file():
            failures.append(f"{name}: sidecar {sidecar_path.name} is missing")
            continue
        recorded = json.loads(sidecar_path.read_text(encoding="utf-8"))
        actual = build_sidecar(name)
        if recorded.get("tree") != actual["tree"]:
            failures.append(
                f"{name}: tree digest drifted: recorded {recorded.get('tree')} "
                f"actual {actual['tree']}"
            )
        else:
            print(f"PASS {name}: {actual['tree']['file_count']} files, sha256 {actual['tree']['sha256']}")
    if failures:
        for failure in failures:
            print(f"FAIL {failure}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
