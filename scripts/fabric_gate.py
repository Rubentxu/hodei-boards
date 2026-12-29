#!/usr/bin/env python3
"""Fabric connector licence gate (HDB-276, KUBE-02).

Two guarantees, one reproducible command surface:

* ``verify-proto`` compares the vendored proto bytes with the pinned
  Fabric revision and its SPDX inventory row.
* ``check-base`` proves the base lot (cargo package listing, no
  generated stubs tracked, automatic ``git archive`` tarball) ships
  neither the proto nor code generated from it.
* ``check-connector`` proves publishing a ``fabric-wire`` build is
  blocked unless a holder decision is recorded in
  ``legal/fabric-concession.md``. With the record still ``pending``
  the command rejects: that rejection is the negative control.
* ``evidence`` runs every check (including a synthetic granted
  record in a temp file, never in the repo) and writes a receipt.

Run from the repo root, e.g.::

    python3 scripts/fabric_gate.py check-base
    python3 scripts/fabric_gate.py check-connector
    python3 scripts/fabric_gate.py verify-proto --fabric-repo <checkout>
    python3 scripts/fabric_gate.py evidence --fabric-repo <checkout>
"""

import argparse
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

SCRIPT_ROOT = Path(__file__).resolve().parent.parent

FABRIC_REPO_URL = "https://github.com/Rubentxu/pipelinek-fabric"
FABRIC_REVISION = "7f9da6bf505add115a3eb386b913135f66fbea59"
PROTO_PATH_IN_FABRIC = "adapters/control-api/proto/src/main/proto/fabric_control.proto"
PROTO_PATH_IN_BOARDS = "crates/hodei-boards/proto/fabric_control.proto"
PROTO_PACKAGE_PATH = "proto/fabric_control.proto"
PROTO_SHA256 = "812949e01e66c2c3b444bc386b926eb74a8bd3aa5e41eda7d531055c6f587b56"
FABRIC_INVENTORY_PATH = "tools/license-spdx.tsv"
FABRIC_INVENTORY_MODULE = "adapters/control-api/proto"
FABRIC_SPDX = "AGPL-3.0-or-later"
DEFAULT_RECORD = "legal/fabric-concession.md"
APPROVED_ROUTES = ("permissive-additional", "agpl-approved")
KNOWN_KEYS = (
    "decision",
    "holder",
    "fabric_repo",
    "fabric_revision",
    "proto_path_in_fabric",
    "proto_path_in_boards",
    "proto_sha256",
    "fabric_spdx",
    "fabric_inventory",
    "route",
    "notices",
    "recorded_in_fabric",
)


def sha256_hex(data):
    return hashlib.sha256(data).hexdigest()


def boards_proto_path(root):
    return Path(root) / PROTO_PATH_IN_BOARDS


def boards_proto_sha256(root):
    return sha256_hex(boards_proto_path(root).read_bytes())


def parse_record(text):
    """Extract ``key: value`` pairs from the concession record.

    Duplicate keys are rejected (ValueError): silently keeping the
    last value would let a second line quietly override the recorded
    decision fields.
    """
    record = {}
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or stripped.startswith("```"):
            continue
        match = re.match(r"^([a-z0-9_]+):\s*(.*)$", stripped)
        if match and match.group(1) in KNOWN_KEYS:
            key = match.group(1)
            if key in record:
                raise ValueError("duplicate key in concession record: %s" % key)
            record[key] = match.group(2).strip()
    return record


def evaluate_record(record, actual_sha256):
    """Return (allowed, reasons). Blocked unless every field holds.

    Mirrors legal/fabric-concession.md ("Publicar el conector exige
    registrar antes"): granted decision by a named holder, an approved
    route (with notices on the AGPL route), the exact proto
    destinations in both trees and their SHA-256, the pinned Fabric
    revision/repo/SPDX/inventory row, and the equivalent record
    registered in the Fabric tree (recorded_in_fabric: true).
    """
    reasons = []
    if record.get("decision") != "granted":
        reasons.append(
            "decision is %r, not 'granted' (no holder decision recorded)"
            % (record.get("decision") or "<missing>")
        )
    if not record.get("holder"):
        reasons.append("holder is empty (decision not attributable)")
    if (record.get("recorded_in_fabric") or "") != "true":
        reasons.append(
            "recorded_in_fabric is %r, not 'true' (no equivalent record in the Fabric tree)"
            % (record.get("recorded_in_fabric") or "<missing>")
        )
    revision = record.get("fabric_revision", "")
    if revision != FABRIC_REVISION:
        reasons.append(
            "fabric_revision %r is not the pinned revision %r"
            % (revision, FABRIC_REVISION)
        )
    if record.get("fabric_repo") != FABRIC_REPO_URL:
        reasons.append(
            "fabric_repo %r is not the pinned repo %r"
            % (record.get("fabric_repo"), FABRIC_REPO_URL)
        )
    if record.get("proto_path_in_fabric") != PROTO_PATH_IN_FABRIC:
        reasons.append(
            "proto_path_in_fabric %r is not the pinned path %r"
            % (record.get("proto_path_in_fabric"), PROTO_PATH_IN_FABRIC)
        )
    if record.get("proto_path_in_boards") != PROTO_PATH_IN_BOARDS:
        reasons.append(
            "proto_path_in_boards %r is not the pinned path %r"
            % (record.get("proto_path_in_boards"), PROTO_PATH_IN_BOARDS)
        )
    if record.get("fabric_spdx") != FABRIC_SPDX:
        reasons.append(
            "fabric_spdx %r is not the inventoried %r"
            % (record.get("fabric_spdx"), FABRIC_SPDX)
        )
    inventory = record.get("fabric_inventory") or ""
    if FABRIC_INVENTORY_PATH not in inventory or FABRIC_INVENTORY_MODULE not in inventory:
        reasons.append(
            "fabric_inventory %r does not name %s row %s"
            % (inventory, FABRIC_INVENTORY_PATH, FABRIC_INVENTORY_MODULE)
        )
    recorded_sha = record.get("proto_sha256", "")
    if recorded_sha != actual_sha256:
        reasons.append(
            "proto_sha256 %r does not match the vendored proto bytes %r"
            % (recorded_sha, actual_sha256)
        )
    route = record.get("route", "")
    if route not in APPROVED_ROUTES:
        reasons.append(
            "route %r is not an approved route %s" % (route, APPROVED_ROUTES)
        )
    if route == "agpl-approved" and not record.get("notices"):
        reasons.append("route is agpl-approved but notices are empty")
    return (not reasons), reasons


def connector_gate(root, record_path=None):
    """Check the concession record; return (allowed, lines)."""
    root = Path(root)
    path = Path(record_path) if record_path else root / DEFAULT_RECORD
    lines = []
    if not path.is_file():
        return False, [
            "BLOCKED connector publication: no concession record at %s" % path
        ]
    try:
        record = parse_record(path.read_text(encoding="utf-8"))
    except ValueError as exc:
        return False, [
            "BLOCKED connector publication: %s in %s" % (exc, path)
        ]
    actual = boards_proto_sha256(root)
    allowed, reasons = evaluate_record(record, actual)
    lines.append("record: %s" % path)
    lines.append("decision: %s" % (record.get("decision") or "<missing>"))
    lines.append("route: %s" % (record.get("route") or "<missing>"))
    lines.append("proto_sha256 (vendored): %s" % actual)
    if allowed:
        lines.append("ALLOWED connector publication: recorded decision holds")
    else:
        lines.append("BLOCKED connector publication:")
        lines.extend("  - %s" % reason for reason in reasons)
    return allowed, lines


def _run(cmd, cwd, binary=False):
    result = subprocess.run(
        cmd, cwd=cwd, capture_output=True, check=False
    )
    return result


def verify_proto(root, fabric_repo=None):
    """Compare vendored proto bytes with the pin (and Fabric, if given)."""
    root = Path(root)
    lines = []
    problems = []
    actual = boards_proto_sha256(root)
    lines.append("boards proto: %s" % PROTO_PATH_IN_BOARDS)
    lines.append("boards sha256: %s" % actual)
    lines.append("pinned sha256: %s" % PROTO_SHA256)
    if actual != PROTO_SHA256:
        problems.append("vendored proto bytes drifted from the pin")
    if fabric_repo:
        fabric_repo = Path(fabric_repo)
        remote = _run(
            ["git", "-C", str(fabric_repo), "show",
             "%s:%s" % (FABRIC_REVISION, PROTO_PATH_IN_FABRIC)],
            cwd=root,
        )
        if remote.returncode != 0:
            problems.append(
                "cannot read %s at %s from %s"
                % (PROTO_PATH_IN_FABRIC, FABRIC_REVISION[:12], fabric_repo)
            )
        else:
            remote_sha = sha256_hex(remote.stdout)
            lines.append("fabric sha256 at %s: %s" % (FABRIC_REVISION[:12], remote_sha))
            if remote_sha != actual:
                problems.append("fabric proto bytes differ from vendored bytes")
        inv = _run(
            ["git", "-C", str(fabric_repo), "show",
             "%s:%s" % (FABRIC_REVISION, FABRIC_INVENTORY_PATH)],
            cwd=root,
        )
        if inv.returncode != 0:
            problems.append("cannot read %s at the pinned revision" % FABRIC_INVENTORY_PATH)
        else:
            row = None
            for inv_line in inv.stdout.decode("utf-8", "replace").splitlines():
                parts = inv_line.split("\t")
                if parts and parts[0] == FABRIC_INVENTORY_MODULE:
                    row = parts
                    break
            if row is None:
                problems.append("inventory row for %s not found" % FABRIC_INVENTORY_MODULE)
            else:
                lines.append(
                    "fabric inventory row: %s\t%s\t%s"
                    % (row[0], row[1] if len(row) > 1 else "", row[2] if len(row) > 2 else "")
                )
                if len(row) < 2 or row[1] != FABRIC_SPDX:
                    problems.append("inventory SPDX is not %s" % FABRIC_SPDX)
    return (not problems), lines + (["FAIL: %s" % p for p in problems] or ["OK proto bytes match the pin"])


def package_list_violations(listing):
    """Pure check over `cargo package --list` output lines."""
    violations = []
    for entry in listing:
        entry = entry.strip()
        if entry == PROTO_PACKAGE_PATH or entry.startswith("proto/"):
            violations.append("package includes the proto: %s" % entry)
        if entry.endswith(".pb.rs"):
            violations.append("package includes generated stubs: %s" % entry)
    return violations


def check_base(root):
    """Prove the base lot excludes proto and generated code."""
    root = Path(root)
    lines = []
    failures = []

    cargo = _run(
        ["cargo", "package", "--list", "-p", "hodei-boards",
         "--offline", "--allow-dirty"],
        cwd=root,
    )
    if cargo.returncode != 0:
        failures.append("cargo package --list failed: %s" % cargo.stderr.decode("utf-8", "replace")[:400])
    else:
        listing = cargo.stdout.decode("utf-8", "replace").splitlines()
        violations = package_list_violations(listing)
        lines.append("cargo package --list: %d entries" % len(listing))
        if violations:
            failures.extend(violations)
        else:
            lines.append("cargo package: no proto, no generated stubs")

    tracked = _run(["git", "-C", str(root), "ls-files"], cwd=root)
    if tracked.returncode == 0:
        generated = [
            p for p in tracked.stdout.decode("utf-8", "replace").splitlines()
            if p.endswith(".pb.rs")
        ]
        if generated:
            failures.append("tracked generated stubs: %s" % generated)
        else:
            lines.append("tracked files: no *.pb.rs generated stubs")

    archive = _run(["git", "-C", str(root), "archive", "HEAD"], cwd=root, binary=True)
    if archive.returncode != 0:
        failures.append(
            "git archive HEAD failed (uncommitted change not yet in HEAD?): %s"
            % archive.stderr.decode("utf-8", "replace")[:300]
        )
    else:
        with tarfile.open(fileobj=io.BytesIO(archive.stdout), mode="r:") as tar:
            names = tar.getnames()
        leaked = [n for n in names if n.endswith(PROTO_PATH_IN_BOARDS) or n.endswith(".pb.rs")]
        lines.append("git archive HEAD: %d entries" % len(names))
        if leaked:
            failures.append("automatic tarball includes proto/stubs: %s" % leaked)
        else:
            lines.append("automatic tarball: no proto, no generated stubs")

    ok = not failures
    lines.extend("FAIL: %s" % f for f in failures)
    if ok:
        lines.append("OK base lot excludes proto and generated code")
    return ok, lines


def _version_line(cmd):
    try:
        result = subprocess.run(cmd, capture_output=True, check=False)
        text = result.stdout.decode("utf-8", "replace").strip().splitlines()
        return text[0] if text else "<no output>"
    except OSError as exc:
        return "<unavailable: %s>" % exc


def build_evidence(root, fabric_repo=None, out=None):
    """Run all checks and assemble the receipt dict (see module doc)."""
    root = Path(root)
    verify_ok, verify_lines = verify_proto(root, fabric_repo)
    base_ok, base_lines = check_base(root)
    allowed, connector_lines = connector_gate(root)
    actual_sha = boards_proto_sha256(root)

    synthetic = {
        "decision": "granted",
        "holder": "synthetic-positive-control (not a real grant)",
        "fabric_repo": FABRIC_REPO_URL,
        "fabric_revision": FABRIC_REVISION,
        "proto_path_in_fabric": PROTO_PATH_IN_FABRIC,
        "proto_path_in_boards": PROTO_PATH_IN_BOARDS,
        "proto_sha256": actual_sha,
        "fabric_spdx": FABRIC_SPDX,
        "fabric_inventory": "%s (fila %s)" % (FABRIC_INVENTORY_PATH, FABRIC_INVENTORY_MODULE),
        "route": "permissive-additional",
        "notices": "synthetic",
        "recorded_in_fabric": "true",
    }
    synth_ok, synth_reasons = evaluate_record(synthetic, actual_sha)
    wrong_sha = dict(synthetic, proto_sha256="0" * 64)
    wrong_ok, wrong_reasons = evaluate_record(wrong_sha, actual_sha)

    receipt = {
        "task": "HDB-276",
        "milestone": "KUBE-02",
        "pin": {
            "fabric_repo": FABRIC_REPO_URL,
            "fabric_revision": FABRIC_REVISION,
            "proto_path_in_fabric": PROTO_PATH_IN_FABRIC,
            "proto_path_in_boards": PROTO_PATH_IN_BOARDS,
            "proto_sha256": PROTO_SHA256,
            "fabric_spdx": FABRIC_SPDX,
        },
        "versions": {
            "python": _version_line([sys.executable, "--version"]),
            "cargo": _version_line(["cargo", "--version"]),
            "rustc": _version_line(["rustc", "--version"]),
            "git": _version_line(["git", "--version"]),
        },
        "verify_proto": {"ok": verify_ok, "lines": verify_lines},
        "check_base": {"ok": base_ok, "lines": base_lines},
        "check_connector_repo_record": {
            "allowed": allowed,
            "lines": connector_lines,
            "expected_in_pending_state": "blocked",
        },
        "synthetic_positive": {"allowed": synth_ok, "reasons": synth_reasons},
        "synthetic_wrong_sha": {"allowed": wrong_ok, "reasons": wrong_reasons},
        "fabric_repo_arg": str(fabric_repo) if fabric_repo else None,
        "legal_decision_state": "pending-human (no grant recorded)",
        "mechanism_ok": bool(
            verify_ok and base_ok and not allowed and synth_ok and not wrong_ok
        ),
    }
    if out:
        Path(out).write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
    return receipt


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    p_verify = sub.add_parser("verify-proto")
    p_verify.add_argument("--fabric-repo", default=None)
    sub.add_parser("check-base")
    p_conn = sub.add_parser("check-connector")
    p_conn.add_argument("--record", default=None)
    p_ev = sub.add_parser("evidence")
    p_ev.add_argument("--fabric-repo", default=None)
    p_ev.add_argument("--out", default=None)
    args = parser.parse_args(argv)

    if args.command == "verify-proto":
        ok, lines = verify_proto(SCRIPT_ROOT, args.fabric_repo)
    elif args.command == "check-base":
        ok, lines = check_base(SCRIPT_ROOT)
    elif args.command == "check-connector":
        ok, lines = connector_gate(SCRIPT_ROOT, args.record)
    else:
        receipt = build_evidence(SCRIPT_ROOT, args.fabric_repo, args.out)
        lines = [
            "verify_proto ok=%s" % receipt["verify_proto"]["ok"],
            "check_base ok=%s" % receipt["check_base"]["ok"],
            "connector (pending record) allowed=%s" % receipt["check_connector_repo_record"]["allowed"],
            "synthetic positive allowed=%s" % receipt["synthetic_positive"]["allowed"],
            "synthetic wrong-sha allowed=%s" % receipt["synthetic_wrong_sha"]["allowed"],
            "mechanism_ok=%s" % receipt["mechanism_ok"],
        ]
        if args.out:
            lines.append("receipt written: %s" % args.out)
        ok = receipt["mechanism_ok"]
    for line in lines:
        print(line)
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
