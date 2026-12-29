#!/usr/bin/env python3
"""Sign an artifact and its provenance, offline (HDB-291).

One fail-closed issuing lane, in order:

1. Vulnerability gate over ``Cargo.lock`` (``cargo audit``). Any
   entry in ``vulnerabilities.list`` blocks unless a *current*
   exception in ``security/signing/vuln-exceptions.json`` covers
   its advisory id (non-empty justification and ``expires`` not in
   the past, UTC). Unmaintained/unsound/yanked warnings are
   reported in the provenance, never blocking. The advisory
   database completeness check is strict by default: the db must
   be a git checkout with a resolvable HEAD, a non-empty
   ``crates/`` directory and an ``advisory-count`` of at least
   1000 in the audit report. ``--allow-incomplete-advisories``
   degrades explicitly (declared in the provenance); it never
   defaults on. ``--audit-json`` feeds a previously captured
   ``cargo audit --format json`` report (used by the synthetic
   negative tests); the count check then applies to that report.

2. SBOM (SPDX 2.3 JSON subset) over the crates of the binary:
   ``cargo metadata --filter-platform x86_64-unknown-linux-gnu``
   resolve graph, normal+build edges only, reachable from the
   ``hodei-boards`` binary package, joined against ``Cargo.lock``
   checksums (a mismatch between the two sources aborts). The
   exact scope (included packages and the lock packages omitted
   as dev-only or other-target) is declared in the provenance.
   ``cargo metadata`` without the platform filter does not
   resolve offline on this host (etcetera 0.8.0 is absent from
   the cache, as HDB-278 recorded), hence the filter.

3. Provenance manifest (JSON) binding the artifact SHA-256,
   source SHA, the HDB-279 build-once receipt digest and fields,
   the SBOM digest and scope, the audit outcome, the issuer
   identity and the pinned public-key fingerprint. The manifest
   bytes are signed with ``cosign sign-blob`` using a local key
   pair, and so are the artifact bytes themselves. Signing uses
   an empty Sigstore signing config generated in a temporary
   directory: no Fulcio, no Rekor transparency-log upload, no
   TSA and no network. The result is a Sigstore bundle JSON
   (cosign v3), verifiable offline against the pinned public
   key by ``scripts/verify_provenance.py``.

Secret discipline: the private key must live outside the
repository (an in-repo key path aborts), is only ever handed to
a ``cosign`` subprocess, and is never printed, logged or copied
into any output. Its password comes from the caller's
``COSIGN_PASSWORD`` environment (empty by default for the
exercise keys generated with an empty password); this script
never accepts a password on its command line. When ``--pin``
is given, the derived public key must hash to the pinned
fingerprint and the issuer must equal the pinned identity or
issuance aborts before any signing. KMS and keyless OIDC are
NOT_RUN on this host (no usable KMS/OIDC was found when
probed); a production signer would supply the key from a KMS
URI instead of a file, with the same pin/verify contract.

Exit codes: 0 issued, 1 fail-closed rejection
(``HDB291-FAIL reason=...``), 2 tool/usage error (missing
cosign/cargo-audit, unreadable inputs).
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from datetime import datetime, timezone
from pathlib import Path

HOST_TARGET = "x86_64-unknown-linux-gnu"
BINARY_PACKAGE = "hodei-boards"
SHA40 = re.compile(r"^[0-9a-f]{40}$")
SHA256_HEX = re.compile(r"^[0-9a-f]{64}$")
MIN_ADVISORY_COUNT = 1000
TASK = "HDB-291"


class SignError(Exception):
    def __init__(self, reason, detail):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail


class ToolError(Exception):
    pass


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run_command(cmd, cwd=None, env=None, timeout=600):
    proc = subprocess.run(
        [str(part) for part in cmd],
        cwd=str(cwd) if cwd else None,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
        check=False,
    )
    return proc.returncode, proc.stdout, proc.stderr


def cosign_env():
    """Environment for cosign children: caller password or empty."""
    env = dict(os.environ)
    env.setdefault("COSIGN_PASSWORD", "")
    return env


def tail(text, limit=300):
    flat = " ".join((text or "").split())
    return flat[-limit:] if len(flat) > limit else flat


def today_utc():
    return datetime.now(timezone.utc).date()


# --- vulnerability gate -------------------------------------------------


def load_exceptions(path):
    """Validated exception map {advisory_id: entry}; malformed aborts."""
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise SignError("exceptions-unreadable", f"cannot read exceptions: {exc}") from exc
    entries = data.get("exceptions")
    if not isinstance(entries, list):
        raise SignError("exception-invalid", "exceptions file has no 'exceptions' list")
    parsed = {}
    for entry in entries:
        advisory = entry.get("id")
        expires = entry.get("expires")
        justification = entry.get("justification")
        if (
            not isinstance(advisory, str)
            or not advisory.strip()
            or not isinstance(justification, str)
            or not justification.strip()
            or not isinstance(expires, str)
            or not re.fullmatch(r"\d{4}-\d{2}-\d{2}", expires or "")
        ):
            raise SignError(
                "exception-invalid",
                f"malformed exception entry for {advisory!r}: id, justification "
                "and expires (YYYY-MM-DD) are all required",
            )
        try:
            expiry = datetime.strptime(expires, "%Y-%m-%d").date()
        except ValueError as exc:
            raise SignError(
                "exception-invalid", f"exception {advisory} has bad expires {expires!r}"
            ) from exc
        if advisory in parsed:
            raise SignError("exception-invalid", f"duplicate exception for {advisory}")
        parsed[advisory] = {
            "id": advisory,
            "justification": justification.strip(),
            "expires": expires,
            "expiry_date": expiry,
        }
    return parsed


def advisory_ids(audit_report):
    """Vulnerability advisory ids from a cargo-audit JSON report."""
    vulns = (audit_report.get("vulnerabilities") or {}).get("list") or []
    ids = []
    for entry in vulns:
        advisory = entry.get("advisory") or {}
        adv_id = advisory.get("id") or entry.get("id")
        package = (entry.get("package") or {}).get("name") or advisory.get("package") or "?"
        ids.append({"id": adv_id, "package": package, "version": (entry.get("package") or {}).get("version")})
    return ids


def advisory_db_complete(audit_report, db_path, advisory_db_override=None):
    """(complete, reasons) for the advisory database actually used."""
    reasons = []
    db = Path(db_path)
    if advisory_db_override is not None:
        db = Path(advisory_db_override)
    if not db.is_dir():
        reasons.append(f"advisory db {db.name} missing")
    else:
        crates = db / "crates"
        if not crates.is_dir() or not any(crates.iterdir()):
            reasons.append("advisory db crates/ missing or empty")
        code, out, _ = run_command(["git", "-C", str(db), "rev-parse", "--verify", "HEAD"])
        if code != 0 or not SHA40.match(out.strip().lower()):
            reasons.append("advisory db is not a git checkout with resolvable HEAD")
    if audit_report is not None:
        count = (audit_report.get("database") or {}).get("advisory-count")
        if not isinstance(count, int) or count < MIN_ADVISORY_COUNT:
            reasons.append(f"advisory-count {count!r} below {MIN_ADVISORY_COUNT}")
    return (not reasons), reasons


def evaluate_audit(audit_report, exceptions, db_complete, db_reasons, strict_complete):
    """Return the audit summary for the provenance, or abort.

    Blocking criterion (declared in security/signing/vuln-policy.json):
    any vulnerabilities.list entry not covered by a current exception.
    """
    if not db_complete and strict_complete:
        raise SignError(
            "advisory-db-incomplete",
            "advisory database incomplete (" + "; ".join(db_reasons) + "); "
            "refusing to issue provenance in strict mode",
        )
    today = today_utc()
    findings = advisory_ids(audit_report)
    covered, blocking = [], []
    for finding in findings:
        adv_id = finding["id"]
        entry = exceptions.get(adv_id) if adv_id else None
        if entry is not None and entry["expiry_date"] >= today:
            covered.append(
                {"id": adv_id, "package": finding["package"], "expires": entry["expires"]}
            )
        else:
            detail = adv_id or "unknown-id"
            if entry is not None:
                detail += f" (exception expired {entry['expires']})"
            blocking.append(detail)
    if blocking:
        raise SignError(
            "vuln-blocking",
            "blocking vulnerabilities without a current exception: " + ", ".join(blocking),
        )
    warnings = audit_report.get("warnings") or {}
    found_ids = {f["id"] for f in findings}
    summary = {
        "tool": "cargo-audit",
        "advisory_db_complete": bool(db_complete),
        "advisory_db_incomplete_reasons": db_reasons,
        "strict_mode": bool(strict_complete),
        "advisory_count": (audit_report.get("database") or {}).get("advisory-count"),
        "vulnerabilities_found": len(findings),
        "blocking_vulnerabilities": 0,
        "covered_by_exception": covered,
        "unused_exceptions": sorted(set(exceptions) - found_ids),
        "warnings": {kind: len(entries or []) for kind, entries in warnings.items()},
        "cargo_lock_sha256": None,
    }
    return summary


def find_cargo_audit():
    found = shutil.which("cargo-audit")
    if found:
        return found
    candidate = Path.home() / ".cargo" / "bin" / "cargo-audit"
    if candidate.is_file():
        return str(candidate)
    raise ToolError("cargo-audit not found (expected on PATH or ~/.cargo/bin)")


def run_cargo_audit(lock_path, db_path):
    binary = find_cargo_audit()
    cmd = [binary, "audit", "--no-fetch", "--format", "json", "--file", str(lock_path)]
    if db_path:
        cmd += ["--db", str(db_path)]
    code, out, err = run_command(cmd, timeout=300)
    try:
        report = json.loads(out)
    except json.JSONDecodeError as exc:
        raise ToolError(f"cargo audit returned no JSON report (rc={code}): {tail(err or out)}") from exc
    return report


# --- SBOM -----------------------------------------------------------------


def run_metadata(repo):
    code, out, err = run_command(
        [
            "cargo", "metadata", "--locked", "--offline",
            "--filter-platform", HOST_TARGET, "--format-version", "1",
        ],
        cwd=repo,
        timeout=300,
    )
    if code != 0:
        raise ToolError(
            f"cargo metadata (platform-filtered) failed rc={code}: {tail(err or out)}"
        )
    try:
        return json.loads(out)
    except json.JSONDecodeError as exc:
        raise ToolError("cargo metadata returned invalid JSON") from exc


def lock_checksums(repo):
    """{(name, version): (checksum, source)} from Cargo.lock."""
    lock_path = Path(repo) / "Cargo.lock"
    try:
        data = tomllib.loads(lock_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        raise SignError("lock-unreadable", f"cannot parse Cargo.lock: {exc}") from exc
    result = {}
    for package in data.get("package", []):
        result[(package["name"], str(package["version"]))] = (
            package.get("checksum"),
            package.get("source"),
        )
    return result, data.get("package", [])


def reachable_packages(metadata):
    """Package ids reachable from the binary package (normal+build)."""
    packages = {p["id"]: p for p in metadata["packages"]}
    members = set(metadata.get("workspace_members") or [])
    roots = [
        p for p in metadata["packages"]
        if p["name"] == BINARY_PACKAGE and p["id"] in members
    ]
    if not roots:
        raise SignError("sbom-root-missing", f"workspace binary package {BINARY_PACKAGE} not in metadata")
    nodes = {n["id"]: n for n in (metadata.get("resolve") or {}).get("nodes", [])}
    seen, stack = set(), [roots[0]["id"]]
    while stack:
        node_id = stack.pop()
        if node_id in seen:
            continue
        seen.add(node_id)
        for dep in nodes.get(node_id, {}).get("deps", []):
            eligible = False
            for kind in dep.get("dep_kinds") or []:
                if kind.get("kind") in (None, "build") and kind.get("target") in (None, HOST_TARGET):
                    eligible = True
            if eligible and dep["pkg"] not in seen:
                stack.append(dep["pkg"])
    return seen, packages


def spdx_id(index, name, version):
    clean = re.sub(r"[^A-Za-z0-9.-]+", "-", f"{name}-{version}").strip("-")
    return f"SPDXRef-pkg-{index}-{clean}"


def build_sbom(repo, artifact, source_sha, created):
    """SPDX-2.3 JSON subset plus the exact scope declaration."""
    metadata = run_metadata(repo)
    checksums, lock_packages = lock_checksums(repo)
    reachable, packages = reachable_packages(metadata)
    entries = []
    for pkg_id in sorted(reachable):
        pkg = packages[pkg_id]
        key = (pkg["name"], str(pkg["version"]))
        lock_checksum, lock_source = checksums.get(key, (None, None))
        meta_checksum = pkg.get("checksum")
        if lock_checksum and meta_checksum and lock_checksum != meta_checksum:
            raise SignError(
                "sbom-checksum-mismatch",
                f"{key[0]} {key[1]}: Cargo.lock checksum differs from cargo metadata",
            )
        entries.append(
            {
                "name": pkg["name"],
                "version": str(pkg["version"]),
                "license": pkg.get("license") or "NOASSERTION",
                "checksum": meta_checksum or lock_checksum,
                "source": pkg.get("source") or lock_source or "workspace/path",
            }
        )
    entries.sort(key=lambda e: (e["name"], e["version"]))
    reachable_keys = {(e["name"], e["version"]) for e in entries}
    omitted = sorted(
        f"{p['name']} {p['version']}"
        for p in lock_packages
        if (p["name"], str(p["version"])) not in reachable_keys
    )
    spdx_packages = [
        {
            "name": artifact["name"],
            "SPDXID": "SPDXRef-Package-hodei-boards-binary",
            "versionInfo": str(artifact.get("version") or ""),
            "downloadLocation": "NOASSERTION",
            "filesAnalyzed": False,
            "supplier": "Organization: Hodei Boards release pipeline",
            "checksums": [
                {"algorithm": "SHA256", "checksumValue": artifact["sha256"]}
            ],
            "externalRefs": [
                {"referenceCategory": "PACKAGE-MANAGER", "referenceType": "purl",
                 "referenceLocator": f"pkg:cargo/{BINARY_PACKAGE}@{artifact.get('version') or '0'}"}
            ],
        }
    ]
    for index, entry in enumerate(entries):
        package = {
            "name": entry["name"],
            "SPDXID": spdx_id(index, entry["name"], entry["version"]),
            "versionInfo": entry["version"],
            "downloadLocation": "NOASSERTION",
            "filesAnalyzed": False,
            "licenseConcluded": entry["license"],
            "externalRefs": [
                {"referenceCategory": "PACKAGE-MANAGER", "referenceType": "purl",
                 "referenceLocator": f"pkg:cargo/{entry['name']}@{entry['version']}"}
            ],
        }
        if entry["checksum"]:
            package["checksums"] = [
                {"algorithm": "SHA256", "checksumValue": entry["checksum"]}
            ]
        if entry["source"] != "workspace/path":
            package["sourceInfo"] = f"source: {entry['source']}"
        spdx_packages.append(package)
    document = {
        "spdxVersion": "SPDX-2.3",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": f"hodei-boards-{artifact.get('version') or ''}-{source_sha[:12]}",
        "documentNamespace": f"urn:hodei-boards:sbom:{source_sha}",
        "creationInfo": {
            "created": created,
            "creators": ["Tool: scripts/sign_artifacts.py (HDB-291)"],
        },
        "packages": spdx_packages,
        "documentDescribes": ["SPDXRef-Package-hodei-boards-binary"],
    }
    scope = {
        "includes": (
            f"cargo metadata --filter-platform {HOST_TARGET} resolve graph, "
            "normal+build edges reachable from the hodei-boards binary package, "
            "joined against Cargo.lock checksums"
        ),
        "dependency_packages": len(entries),
        "lock_packages_total": len(lock_packages),
        "omitted_lock_packages": omitted,
        "omitted_rule": "lock packages not reachable on the host target via normal/build edges (dev-only or other-target)",
    }
    return document, scope


# --- signing --------------------------------------------------------------


def find_cosign():
    found = shutil.which("cosign")
    if not found:
        raise ToolError("cosign not found on PATH")
    return found


def cosign_version(cosign):
    code, out, _ = run_command([cosign, "version"])
    if code != 0:
        return None
    match = re.search(r"GitVersion:\s*(\S+)", out)
    return match.group(1) if match else out.strip().splitlines()[0] if out.strip() else None


def empty_signing_config(cosign, directory):
    """A Sigstore signing config with no services: fully local signing."""
    config = Path(directory) / "signing-config.json"
    code, _out, err = run_command(
        [cosign, "signing-config", "create", "--out", str(config)], timeout=60
    )
    if code != 0 or not config.is_file():
        raise ToolError(f"cosign signing-config create failed rc={code}: {tail(err)}")
    return config


def derive_public_key(cosign, private_key):
    """PEM public key for a private key; the key itself never leaves cosign."""
    code, out, err = run_command(
        [cosign, "public-key", "--key", str(private_key)], env=cosign_env(), timeout=120
    )
    if code != 0 or "BEGIN PUBLIC KEY" not in out:
        raise SignError(
            "signer-key-unusable",
            f"cannot derive public key from signer (rc={code}): {tail(err)}",
        )
    return out.encode("utf-8")


def load_pin(pin_path, pubkey_path):
    """Pinned trust root: fingerprint of the pubkey file plus issuer."""
    try:
        pin = json.loads(Path(pin_path).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise SignError("pin-unreadable", f"cannot read trust-root pin: {exc}") from exc
    expected = pin.get("public_key_sha256") or ""
    if not SHA256_HEX.match(expected):
        raise SignError("pin-invalid", "pin public_key_sha256 is not SHA-256 hex")
    try:
        actual = sha256_file(pubkey_path)
    except OSError as exc:
        raise SignError("pin-invalid", f"cannot read pinned public key: {exc}") from exc
    if actual != expected:
        raise SignError(
            "signer-not-pinned",
            f"public key fingerprint {actual[:12]}... does not match pin {expected[:12]}...",
        )
    return pin, actual


def sign_blob(cosign, private_key, signing_config, target, bundle_out):
    bundle_out = Path(bundle_out)
    bundle_out.parent.mkdir(parents=True, exist_ok=True)
    code, _out, err = run_command(
        [
            cosign, "sign-blob", "--key", str(private_key),
            "--signing-config", str(signing_config),
            "--bundle", str(bundle_out), "--yes", str(target),
        ],
        env=cosign_env(),
        timeout=300,
    )
    if code != 0 or not bundle_out.is_file():
        raise SignError(
            "signing-failed",
            f"cosign sign-blob failed for {Path(target).name} (rc={code}): {tail(err)}",
        )
    return bundle_out


def create_tempdir(prefix):
    return tempfile.mkdtemp(prefix=prefix)


def cleanup_tempdir(path):
    if path:
        shutil.rmtree(path, ignore_errors=True)


# --- issue flow -----------------------------------------------------------


def default_repo():
    return Path(__file__).resolve().parent.parent


def load_build_receipt(path):
    try:
        receipt = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise SignError("build-receipt-unreadable", f"cannot read build receipt: {exc}") from exc
    source_sha = str(receipt.get("source_sha") or "").lower()
    if not SHA40.match(source_sha):
        raise SignError("build-receipt-unreadable", "build receipt has no valid source_sha")
    if receipt.get("dirty") is not False or receipt.get("profile") != "release":
        raise SignError(
            "build-receipt-not-release",
            f"receipt profile={receipt.get('profile')!r} dirty={receipt.get('dirty')!r}",
        )
    return receipt, source_sha


def issue(args):
    repo = Path(args.repo).resolve()
    artifact = Path(args.artifact)
    if not artifact.is_file():
        raise SignError("artifact-missing", f"{artifact.name} was not produced")
    key = Path(args.key)
    if not key.is_file():
        raise SignError("signer-key-missing", "signing key file not found (path not logged)")
    try:
        key.resolve().relative_to(repo)
        raise SignError(
            "key-inside-repo",
            "private signing key must live outside the repository; refusing",
        )
    except ValueError:
        pass
    cosign = find_cosign()

    # Pin first: the signer must be the pinned root before any work
    # that could be mistaken for issuance (audit/SBOM) is presented.
    fingerprint = None
    pin = None
    if args.pin:
        if not args.pubkey:
            raise SignError("pin-invalid", "--pin requires --pubkey")
        pin, fingerprint = load_pin(args.pin, args.pubkey)
        pinned_issuer = pin.get("issuer")
        if pinned_issuer and pinned_issuer != args.issuer:
            raise SignError(
                "issuer-not-pinned",
                f"issuer {args.issuer!r} does not equal pinned issuer {pinned_issuer!r}",
            )
        derived = derive_public_key(cosign, key)
        if sha256_bytes(derived) != fingerprint:
            raise SignError(
                "signer-not-pinned",
                "signing key does not derive to the pinned public key fingerprint",
            )
    elif args.pubkey:
        derived = derive_public_key(cosign, key)
        if sha256_bytes(derived) != sha256_file(args.pubkey):
            raise SignError(
                "signer-key-mismatch",
                "signing key does not derive to the supplied public key",
            )
        fingerprint = sha256_bytes(derived)

    # 1. Vulnerability gate (before any signature exists).
    lock_path = repo / "Cargo.lock"
    lock_sha = sha256_file(lock_path)
    exceptions = load_exceptions(args.exceptions)
    strict = not args.allow_incomplete_advisories
    if args.audit_json:
        try:
            audit_report = json.loads(Path(args.audit_json).read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            raise ToolError(f"cannot read --audit-json report: {exc}") from exc
        db_path = args.advisory_db or str(Path.home() / ".cargo" / "advisory-db")
    else:
        db_path = args.advisory_db or str(Path.home() / ".cargo" / "advisory-db")
        # Fail fast on an evidently incomplete database, before
        # cargo-audit is asked to read it.
        pre_complete, pre_reasons = advisory_db_complete(None, db_path, args.advisory_db)
        if not pre_complete and strict:
            raise SignError(
                "advisory-db-incomplete",
                "advisory database incomplete (" + "; ".join(pre_reasons) + "); "
                "refusing to issue provenance in strict mode",
            )
        audit_report = run_cargo_audit(lock_path, args.advisory_db)
    db_complete, db_reasons = advisory_db_complete(audit_report, db_path, args.advisory_db)
    audit_summary = evaluate_audit(audit_report, exceptions, db_complete, db_reasons, strict)
    audit_summary["cargo_lock_sha256"] = lock_sha
    audit_summary["exceptions_file"] = Path(args.exceptions).name

    # Build receipt binding.
    receipt, source_sha = load_build_receipt(args.build_receipt)
    receipt_artifact_sha = ((receipt.get("artifact") or {}).get("sha256") or "")
    artifact_sha = sha256_file(artifact)
    if args.artifact_kind == "release-binary" and artifact_sha != receipt_artifact_sha:
        raise SignError(
            "build-receipt-mismatch",
            "artifact bytes do not hash to the build receipt artifact SHA-256",
        )

    created = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    artifact_info = {
        "kind": args.artifact_kind,
        "name": artifact.name,
        "sha256": artifact_sha,
        "size_bytes": artifact.stat().st_size,
        "version": receipt.get("version"),
    }

    # 2. SBOM.
    sbom_document, sbom_scope = build_sbom(repo, artifact_info, source_sha, created)
    sbom_bytes = (json.dumps(sbom_document, indent=2, sort_keys=True) + "\n").encode("utf-8")
    sbom_sha = sha256_bytes(sbom_bytes)
    if args.sbom_out:
        out = Path(args.sbom_out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_bytes(sbom_bytes)

    # 3. Provenance manifest, then sign manifest and artifact.
    provenance = {
        "schema": "hodei-boards-provenance/1",
        "task": TASK,
        "created_at": created,
        "artifact": {
            "kind": artifact_info["kind"],
            "name": artifact_info["name"],
            "sha256": artifact_sha,
            "size_bytes": artifact_info["size_bytes"],
            "version": artifact_info["version"],
        },
        "source_sha": source_sha,
        "build_receipt": {
            "file_sha256": sha256_file(args.build_receipt),
            "built_at": receipt.get("built_at"),
            "version": receipt.get("version"),
            "profile": receipt.get("profile"),
            "target": receipt.get("target"),
            "artifact_sha256": receipt_artifact_sha or None,
            "cargo_lock_sha256": receipt.get("cargo_lock_sha256"),
            "rustc_release": receipt.get("rustc_release"),
            "toolchain_pin": receipt.get("toolchain_pin"),
        },
        "issuer": {
            "identity": args.issuer,
            "public_key_sha256": fingerprint,
            "pinned": bool(pin),
            "signing": "cosign sign-blob, local key pair, empty Sigstore signing config (no Fulcio/Rekor/TSA, no network)",
            "cosign_version": cosign_version(cosign),
        },
        "sbom": {
            "sha256": sbom_sha,
            "format": "SPDX-2.3 JSON subset (document + packages)",
            "scope": sbom_scope,
        },
        "audit": audit_summary,
        "signing_basis": args.signing_basis,
    }
    provenance_path = Path(args.provenance_out)
    provenance_path.parent.mkdir(parents=True, exist_ok=True)
    provenance_path.write_text(
        json.dumps(provenance, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    tmpdir = create_tempdir("hdb291-sign-")
    try:
        config = empty_signing_config(cosign, tmpdir)
        bundle_out = Path(args.bundle_out) if args.bundle_out else Path(
            str(provenance_path) + ".bundle.json"
        )
        sign_blob(cosign, key, config, provenance_path, bundle_out)
        artifact_bundle_out = (
            Path(args.artifact_bundle_out)
            if args.artifact_bundle_out
            else Path(str(provenance_path) + ".artifact.bundle.json")
        )
        sign_blob(cosign, key, config, artifact, artifact_bundle_out)
    finally:
        cleanup_tempdir(tmpdir)
    return {
        "artifact_sha256": artifact_sha,
        "provenance_sha256": sha256_file(provenance_path),
        "sbom_sha256": sbom_sha,
        "sbom_packages": sbom_scope["dependency_packages"],
        "source_sha": source_sha,
        "audit": audit_summary,
    }


DEFAULT_ISSUER = "hodei-boards pipelinek build-once signer"
DEFAULT_BASIS = (
    "local cosign key pair; KMS/keyless OIDC NOT_RUN on this host; "
    "production trust root is an operator decision"
)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo", default=str(default_repo()), help="repository root")
    parser.add_argument("--artifact", required=True, help="artifact file to bind and sign")
    parser.add_argument(
        "--artifact-kind",
        default="generic",
        choices=(
            "release-binary", "release-package-tarball", "npm-tarball",
            "oci-image-descriptor", "generic",
        ),
    )
    parser.add_argument("--build-receipt", required=True, help="HDB-279 build-once receipt JSON")
    parser.add_argument("--key", required=True, help="cosign private key OUTSIDE the repo (never logged)")
    parser.add_argument("--pubkey", default=None, help="cosign public key matching --key")
    parser.add_argument("--pin", default=None, help="trust-root pin JSON (requires --pubkey)")
    parser.add_argument("--issuer", default=DEFAULT_ISSUER, help="declared issuer identity")
    parser.add_argument("--signing-basis", default=DEFAULT_BASIS, help="declared signing basis")
    parser.add_argument("--provenance-out", required=True, help="provenance JSON to write and sign")
    parser.add_argument("--bundle-out", default=None, help="Sigstore bundle for the provenance (default: <provenance>.bundle.json)")
    parser.add_argument("--artifact-bundle-out", default=None, help="Sigstore bundle for the artifact bytes (default: <provenance>.artifact.bundle.json)")
    parser.add_argument("--sbom-out", default=None, help="optional SPDX SBOM JSON path")
    parser.add_argument(
        "--exceptions",
        default=str(default_repo() / "security" / "signing" / "vuln-exceptions.json"),
        help="vulnerability exceptions JSON",
    )
    parser.add_argument("--audit-json", default=None, help="pre-captured cargo-audit JSON report (tests)")
    parser.add_argument("--advisory-db", default=None, help="advisory database path override")
    parser.add_argument(
        "--allow-incomplete-advisories",
        action="store_true",
        help="degrade explicitly when the advisory db is incomplete (declared in provenance)",
    )
    args = parser.parse_args(argv)
    try:
        result = issue(args)
    except SignError as exc:
        print(f"HDB291-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    except ToolError as exc:
        print(f"HDB291-TOOL-FAIL detail={exc}", file=sys.stderr)
        return 2
    print(
        "HDB291-PASS issue "
        f"artifact={Path(args.artifact).name} sha256={result['artifact_sha256']} "
        f"provenance_sha256={result['provenance_sha256']} "
        f"sbom_sha256={result['sbom_sha256']} sbom_packages={result['sbom_packages']} "
        f"source_sha={result['source_sha'][:12]} "
        f"audit_blocking={result['audit']['blocking_vulnerabilities']} "
        f"audit_warnings={result['audit']['warnings']}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())




