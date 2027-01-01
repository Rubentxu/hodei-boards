#!/usr/bin/env python3
"""Verified Linux distribution lane for consuming Hodei Boards (HDB-421).

A clean Linux machine can consume a release package without a source
checkout and without a Rust toolchain: this script resolves an
artifact by version and platform from a distribution catalog, verifies
identity and provenance against trusted material, and only then
activates the package through the existing packaging/install.sh
versioned-prefix installer (atomic current switch, N-1 rollback and
data-preserving uninstall live in rollback.sh / uninstall.sh).

Trust model, stated honestly:

- The trusted material is supplied by the consumer, never read from
  the untrusted catalog: a pinned trust-root public key plus its
  fingerprint pin (same contract as security/signing and
  scripts/verify_provenance.py) and the out-of-band expected tarball
  SHA-256 (from the delivery receipt). Without them the lane fails
  closed.
- A public channel is not implemented because no publication is
  authorized: public always fails with reason=public-channel-pending.
  Staging catalogs are marked kind=test-destination, published=false
  and announcesAvailability=false; a staging exercise never announces
  availability.
- The embedded package manifest and build-once receipt are verified
  again by install.sh (per-file SHA-256, platform triple, glibc floor
  and --version smoke). The consumer lane additionally pins the
  manifest SHA-256 out of band through HDB421_EXPECTED_MANIFEST_SHA256
  so the installer activates exactly the bytes that were verified.
- Bootstrap limit: the installer and rollback/uninstall utilities
  travel in the test destination alongside the catalog; their SHA-256
  is recorded and printed, and --expected-installer-sha256 can pin the
  installer out of band. They are not covered by the artifact
  provenance, which binds the tarball.

Subcommands:

stage    operator/test side: build a test-destination catalog from a
         package directory, its deterministic tarball and the signed
         provenance of that tarball. Only staging is accepted; public
         is refused.
resolve  consumer side: resolve (version, platform) on a channel to an
         artifact entry. public fails closed.
install  consumer side: resolve, verify identity and provenance against
         trusted material, then activate in a personal prefix via
         install.sh.

Every failure prints HDB421-FAIL reason=<stable> detail=... on stderr
and exits 1; usage errors exit 2.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

CHANNELS_SCHEMA = "hdb421-channels/1"
CATALOG_SCHEMA = "hdb421-distribution/1"
PROVENANCE_SCHEMA = "hodei-boards-provenance/1"
SHA256_HEX = re.compile(r"^[0-9a-f]{64}$")
SHA40 = re.compile(r"^[0-9a-f]{40}$")
TOOL_FILES = {
    "installer": "install.sh",
    "rollback": "rollback.sh",
    "uninstall": "uninstall.sh",
    "backup": "backup.sh",
    "restore": "restore.sh",
    "resolver": "distribution.py",
}


class DistributionError(Exception):
    """Fail-closed rejection with a stable machine reason."""

    def __init__(self, reason, detail):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail


def fail(reason, detail):
    raise DistributionError(reason, detail)


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def load_json(path, reason, what):
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        fail(reason, f"cannot read {what} {path}: {exc}")


def tail(text, limit=300):
    flat = " ".join((text or "").split())
    return flat[-limit:] if len(flat) > limit else flat


def default_channels_path():
    return Path(__file__).resolve().parent / "distribution.json"


def load_channels(path):
    doc = load_json(path, "channels-unreadable", "channel descriptor")
    if doc.get("schema") != CHANNELS_SCHEMA:
        fail("channels-invalid", f"unexpected schema {doc.get('schema')!r}")
    public = doc.get("public") or {}
    staging = doc.get("staging") or {}
    if (
        public.get("published") is not False
        or public.get("authorized") is not False
        or public.get("announcesAvailability") is not False
    ):
        fail(
            "public-state-invalid",
            "public channel must stay pending/unauthorized/unannounced until a separate authorization exists",
        )
    if (
        staging.get("kind") != "staging"
        or staging.get("published") is not False
        or staging.get("announcesAvailability") is not False
    ):
        fail("staging-state-invalid", "staging must be a test-only, unannounced destination")
    return doc


def safe_join(root, rel):
    if not rel or str(rel).startswith("/") or ".." in Path(rel).parts:
        fail("unsafe-artifact-path", str(rel))
    root_resolved = Path(root).resolve()
    candidate = (root_resolved / rel).resolve()
    if candidate != root_resolved and root_resolved not in candidate.parents:
        fail("unsafe-artifact-path", str(rel))
    return candidate


def safe_extract_tarball(tar_path, dest):
    dest = Path(dest)
    try:
        with tarfile.open(tar_path, "r:gz") as tar:
            for member in tar.getmembers():
                parts = Path(member.name).parts
                if (
                    member.name.startswith("/")
                    or ".." in parts
                    or member.issym()
                    or member.islnk()
                ):
                    fail("unsafe-tarball", member.name)
            try:
                tar.extractall(dest, filter="data")
            except TypeError:
                tar.extractall(dest)
    except (OSError, tarfile.TarError) as exc:
        fail("tarball-unreadable", str(exc))


def verify_pin(pubkey_path, pin_path):
    pin = load_json(pin_path, "pin-unreadable", "trust-root pin")
    expected = str(pin.get("public_key_sha256") or "")
    if not SHA256_HEX.match(expected):
        fail("pin-invalid", "pin public_key_sha256 is not SHA-256 hex")
    pubkey_path = Path(pubkey_path)
    if not pubkey_path.is_file():
        fail("trust-root-missing", f"public key file not found: {pubkey_path}")
    actual = sha256_file(pubkey_path)
    if actual != expected:
        fail(
            "root-fingerprint-mismatch",
            f"public key fingerprint {actual[:12]}... does not match pinned root {expected[:12]}...",
        )
    return pin, actual


def cosign_verify_blob(pubkey, bundle, artifact):
    cosign = shutil.which("cosign")
    if not cosign:
        fail("cosign-missing", "cosign not found on PATH (required to verify signed provenance)")
    try:
        proc = subprocess.run(
            [
                cosign, "verify-blob", "--key", str(pubkey),
                "--bundle", str(bundle),
                "--rekor-threshold=0", "--timestamp-threshold=0",
                str(artifact),
            ],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            timeout=180, check=False,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        fail("cosign-failed", str(exc))
    if proc.returncode != 0:
        fail(
            "signature-invalid",
            f"cosign verify-blob rejected the bundle (rc={proc.returncode}): "
            f"{tail(proc.stderr or proc.stdout)}",
        )


def load_staging_catalog(catalog_path):
    path = Path(catalog_path)
    catalog = load_json(path, "catalog-unreadable", "distribution catalog")
    if catalog.get("schema") != CATALOG_SCHEMA:
        fail("catalog-invalid", f"unexpected schema {catalog.get('schema')!r}")
    if catalog.get("channel") != "staging":
        if catalog.get("channel") == "public":
            fail("public-channel-pending", "public catalog is not authorized or published")
        fail("channel-not-authorized", f"unexpected channel {catalog.get('channel')!r}")
    if catalog.get("kind") != "test-destination":
        fail("channel-not-authorized", f"staging catalog kind must be test-destination, got {catalog.get('kind')!r}")
    if catalog.get("published") is not False or catalog.get("announcesAvailability") is not False:
        fail(
            "test-destination-overclaim",
            "a test-destination catalog cannot claim publication or availability",
        )
    entries = catalog.get("entries")
    if not isinstance(entries, list):
        fail("catalog-invalid", "entries list is missing")
    return catalog


def platform_matches(platform, query):
    if not query:
        return False
    q = query.strip().lower()
    candidates = [
        str(platform.get("id") or "").lower(),
        str(platform.get("targetTriple") or "").lower(),
        f"{platform.get('os', '')}/{platform.get('arch', '')}".lower(),
        f"{platform.get('os', '')}-{platform.get('arch', '')}".lower(),
    ]
    return q in candidates


def resolve_entry(catalog, version, platform, channel):
    if channel == "public":
        fail(
            "public-channel-pending",
            "no public channel is published or authorized; only the staging test destination is registered",
        )
    if channel != "staging":
        fail("channel-unknown", f"unknown channel {channel!r}")
    entries = catalog.get("entries") or []
    version_entries = [e for e in entries if e.get("version") == version]
    if not version_entries:
        available = sorted({str(e.get("version")) for e in entries})
        fail("version-not-found", f"version {version!r} not in catalog; available={available}")
    matches = [e for e in version_entries if platform_matches(e.get("platform") or {}, platform)]
    if not matches:
        available = sorted({str((e.get("platform") or {}).get("id")) for e in version_entries})
        fail("platform-not-found", f"platform {platform!r} not found for {version}; available={available}")
    if len(matches) > 1:
        fail("platform-ambiguous", f"platform {platform!r} matches {len(matches)} entries")
    entry = matches[0]
    status = (entry.get("platform") or {}).get("status")
    if status == "not-announced":
        fail("platform-not-announced", f"platform {platform!r} is not announced")
    return entry


def require_paths(entry, catalog_dir):
    tarball = safe_join(catalog_dir, (entry.get("tarball") or {}).get("file", ""))
    prov = entry.get("provenance") or {}
    provenance = safe_join(catalog_dir, prov.get("file", ""))
    signature = safe_join(catalog_dir, prov.get("signature", ""))
    sbom = safe_join(catalog_dir, prov["sbom"]) if prov.get("sbom") else None
    return tarball, provenance, signature, sbom


def verify_provenance_material(
    entry, catalog_dir, tarball_path, tarball_sha, trusted_tarball_sha,
    pubkey_path, pin_path, expected_issuer=None,
):
    pin, fingerprint = verify_pin(pubkey_path, pin_path)
    prov_entry = entry.get("provenance") or {}
    provenance_path, signature_path, sbom_path = require_paths(entry, catalog_dir)[1:]
    if not provenance_path.is_file():
        fail("provenance-missing", f"provenance file not found: {provenance_path}")
    if sha256_file(provenance_path) != (prov_entry.get("sha256") or ""):
        fail("provenance-digest-mismatch", "provenance bytes differ from the catalog digest")
    if not signature_path.is_file():
        fail("signature-missing", f"signature bundle not found: {signature_path}")
    provenance = load_json(provenance_path, "provenance-unreadable", "provenance manifest")
    if provenance.get("schema") != PROVENANCE_SCHEMA:
        fail("provenance-invalid", f"unexpected schema {provenance.get('schema')!r}")
    artifact = provenance.get("artifact") or {}
    if artifact.get("sha256") != tarball_sha or tarball_sha != trusted_tarball_sha:
        fail(
            "provenance-artifact-mismatch",
            "signed provenance artifact digest, tarball bytes and trusted anchor do not agree",
        )
    if artifact.get("name") != tarball_path.name:
        fail("provenance-name-mismatch", f"artifact name {artifact.get('name')!r} != {tarball_path.name!r}")
    if artifact.get("version") != entry.get("version"):
        fail("provenance-version-mismatch", "artifact version differs from the resolved version")
    source_sha = str(provenance.get("source_sha") or "")
    if not SHA40.match(source_sha) or source_sha != entry.get("sourceSha"):
        fail("provenance-source-mismatch", "signed source_sha differs from the resolved identity")
    issuer = provenance.get("issuer") or {}
    if issuer.get("public_key_sha256") != fingerprint:
        fail("issuer-root-mismatch", "provenance was not issued under the pinned trust root")
    pinned_issuer = pin.get("issuer")
    identity = issuer.get("identity")
    if not identity:
        fail("provenance-invalid", "provenance declares no issuer identity")
    if pinned_issuer and identity != pinned_issuer:
        fail("issuer-mismatch", f"declared issuer {identity!r} != pinned {pinned_issuer!r}")
    if expected_issuer and identity != expected_issuer:
        fail("issuer-mismatch", f"declared issuer {identity!r} != expected {expected_issuer!r}")
    if sbom_path is not None:
        if not sbom_path.is_file():
            fail("sbom-missing", f"SBOM file not found: {sbom_path}")
        if sha256_file(sbom_path) != ((provenance.get("sbom") or {}).get("sha256") or ""):
            fail("sbom-digest-mismatch", "SBOM bytes do not hash to the signed digest")
        if prov_entry.get("sbom") and sha256_file(sbom_path) != prov_entry.get("sbomSha256"):
            fail("sbom-digest-mismatch", "SBOM bytes differ from the catalog digest")
    cosign_verify_blob(pubkey_path, signature_path, provenance_path)
    return {"issuer": identity, "fingerprint": fingerprint, "source_sha": source_sha}


def copy_if_different(src, dst):
    src, dst = Path(src), Path(dst)
    if dst.exists() and src.resolve() == dst.resolve():
        return
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src, dst)


def cmd_stage(args):
    if args.channel == "public":
        fail(
            "public-channel-pending",
            "publication is not authorized; staging is the only registered test destination",
        )
    if args.channel != "staging":
        fail("channel-unknown", f"unknown channel {args.channel!r}")
    load_channels(args.channels)

    package_dir = Path(args.package_dir)
    tarball_src = Path(args.tarball)
    destination = Path(args.destination)
    manifest_path = package_dir / "package-manifest.json"
    manifest = load_json(manifest_path, "manifest-unreadable", "package manifest")
    if manifest.get("product") != "hodei-boards":
        fail("manifest-invalid", f"unexpected product {manifest.get('product')!r}")
    platform = manifest.get("platform") or {}
    requirements = manifest.get("requirements") or {}
    if not tarball_src.is_file():
        fail("tarball-missing", f"tarball not found: {tarball_src}")

    work = Path(tempfile.mkdtemp(prefix="hdb421-stage-"))
    try:
        safe_extract_tarball(tarball_src, work)
        extracted_manifest = work / "package-manifest.json"
        if not extracted_manifest.is_file():
            fail("manifest-missing", "tarball has no package-manifest.json")
        package_manifest_sha = sha256_file(manifest_path)
        if sha256_file(extracted_manifest) != package_manifest_sha:
            fail("tarball-manifest-mismatch", "tarball package-manifest.json differs from the package directory")
        receipt_path = work / "build-receipt.json"
        if not receipt_path.is_file():
            fail("receipt-missing", "tarball has no build-receipt.json")
        receipt_sha = sha256_file(receipt_path)
        if (manifest.get("buildOnce") or {}).get("receiptSha256") != receipt_sha:
            fail("receipt-mismatch", "embedded receipt hash differs from manifest buildOnce")
    finally:
        shutil.rmtree(work, ignore_errors=True)

    tarball_sha = sha256_file(tarball_src)
    tarball_bytes = tarball_src.stat().st_size

    provenance_src = Path(args.provenance)
    signature_src = Path(args.signature)
    sbom_src = Path(args.sbom) if args.sbom else None
    build_receipt_src = Path(args.build_receipt) if args.build_receipt else None
    if not provenance_src.is_file():
        fail("provenance-missing", f"provenance file not found: {provenance_src}")
    if not signature_src.is_file():
        fail("signature-missing", f"signature bundle not found: {signature_src}")
    pin, fingerprint = verify_pin(args.trust_pub, args.trust_pin)
    provenance = load_json(provenance_src, "provenance-unreadable", "provenance manifest")
    if provenance.get("schema") != PROVENANCE_SCHEMA:
        fail("provenance-invalid", f"unexpected schema {provenance.get('schema')!r}")
    artifact = provenance.get("artifact") or {}
    if artifact.get("sha256") != tarball_sha:
        fail("provenance-artifact-mismatch", "signed provenance does not bind this tarball digest")
    if artifact.get("name") != tarball_src.name:
        fail("provenance-name-mismatch", "signed artifact name differs from the tarball basename")
    if artifact.get("version") != manifest.get("version"):
        fail("provenance-version-mismatch", "signed artifact version differs from the package version")
    source_sha = str(provenance.get("source_sha") or "")
    if not SHA40.match(source_sha) or source_sha[:12] != manifest.get("revision") or source_sha != manifest.get("sourceSha"):
        fail("provenance-source-mismatch", "signed source_sha differs from the package identity")
    issuer = provenance.get("issuer") or {}
    if issuer.get("public_key_sha256") != fingerprint:
        fail("issuer-root-mismatch", "provenance was not issued under the pinned trust root")
    pinned_issuer = pin.get("issuer")
    if not issuer.get("identity") or (pinned_issuer and issuer.get("identity") != pinned_issuer):
        fail("issuer-mismatch", "declared issuer does not match the pinned issuer")
    if build_receipt_src is not None:
        if not build_receipt_src.is_file():
            fail("receipt-missing", f"build receipt not found: {build_receipt_src}")
        if sha256_file(build_receipt_src) != receipt_sha:
            fail("receipt-mismatch", "supplied build receipt differs from the packaged receipt")
        if (provenance.get("build_receipt") or {}).get("file_sha256") != receipt_sha:
            fail("receipt-mismatch", "signed provenance does not bind the packaged receipt")
    sbom_sha = None
    if sbom_src is not None:
        if not sbom_src.is_file():
            fail("sbom-missing", f"SBOM file not found: {sbom_src}")
        sbom_sha = sha256_file(sbom_src)
        if sbom_sha != ((provenance.get("sbom") or {}).get("sha256") or ""):
            fail("sbom-digest-mismatch", "SBOM bytes do not hash to the signed digest")
    cosign_verify_blob(args.trust_pub, signature_src, provenance_src)

    catalog_path = destination / "distribution-catalog.json"
    existing_catalog = load_staging_catalog(catalog_path) if catalog_path.is_file() else None
    if existing_catalog is not None:
        existing_entry = next(
            (
                e for e in existing_catalog["entries"]
                if e.get("version") == manifest.get("version")
                and (e.get("platform") or {}).get("id") == platform.get("id")
            ),
            None,
        )
        if existing_entry is not None:
            same = (
                (existing_entry.get("tarball") or {}).get("sha256") == tarball_sha
                and (existing_entry.get("manifest") or {}).get("sha256") == package_manifest_sha
            )
            if not same:
                fail(
                    "version-conflict",
                    f"{manifest.get('version')} {platform.get('id')} already staged with a different digest",
                )

    destination.mkdir(parents=True, exist_ok=True)
    platform_id = str(platform.get("id") or "unknown").replace("/", "-")
    entry_dir = destination / "artifacts" / f"{manifest.get('version')}-{manifest.get('revision')}-{platform_id}"
    entry_dir.mkdir(parents=True, exist_ok=True)
    tarball_rel = (entry_dir / tarball_src.name).relative_to(destination).as_posix()
    copy_if_different(tarball_src, destination / tarball_rel)
    prov_rel = (entry_dir / "provenance.json").relative_to(destination).as_posix()
    sig_rel = (entry_dir / "provenance.json.bundle.json").relative_to(destination).as_posix()
    copy_if_different(provenance_src, destination / prov_rel)
    copy_if_different(signature_src, destination / sig_rel)
    sbom_rel = None
    if sbom_src is not None:
        sbom_rel = (entry_dir / "sbom.json").relative_to(destination).as_posix()
        copy_if_different(sbom_src, destination / sbom_rel)
    copy_if_different(args.trust_pub, destination / "trust-root.pub")
    copy_if_different(args.trust_pin, destination / "trust-root.json")
    source_tools = Path(__file__).resolve().parent
    tools = {}
    for key, name in TOOL_FILES.items():
        src = source_tools / name
        if not src.is_file():
            fail("tool-missing", f"required tool not found next to distribution.py: {src}")
        copy_if_different(src, destination / name)
        tools[key] = {"file": name, "sha256": sha256_file(destination / name)}

    entry = {
        "version": manifest.get("version"),
        "revision": manifest.get("revision"),
        "sourceSha": manifest.get("sourceSha"),
        "versionLabel": manifest.get("versionLabel"),
        "platform": {
            "id": platform.get("id"),
            "os": platform.get("os"),
            "arch": platform.get("arch"),
            "targetTriple": platform.get("targetTriple"),
            "status": platform.get("status"),
        },
        "requirements": {
            "targetTriple": requirements.get("targetTriple"),
            "glibcRequired": requirements.get("glibcRequired"),
        },
        "tarball": {"file": tarball_rel, "sha256": tarball_sha, "bytes": tarball_bytes},
        "manifest": {"sha256": package_manifest_sha},
        "receipt": {"sha256": receipt_sha},
        "provenance": {
            "file": prov_rel,
            "sha256": sha256_file(destination / prov_rel),
            "signature": sig_rel,
            "sbom": sbom_rel,
            "sbomSha256": sbom_sha,
            "issuer": issuer.get("identity"),
            "sourceSha": source_sha,
            "publicKeySha256": fingerprint,
        },
    }

    idempotent = False
    if existing_catalog is not None:
        catalog = existing_catalog
        existed = any(
            e.get("version") == entry["version"]
            and (e.get("platform") or {}).get("id") == entry["platform"]["id"]
            for e in catalog["entries"]
        )
        if existed:
            catalog["entries"] = [
                entry if (e.get("version") == entry["version"] and (e.get("platform") or {}).get("id") == entry["platform"]["id"]) else e
                for e in catalog["entries"]
            ]
            idempotent = True
        else:
            catalog["entries"].append(entry)
    else:
        catalog = {
            "schema": CATALOG_SCHEMA,
            "task": "HDB-421",
            "channel": "staging",
            "kind": "test-destination",
            "published": False,
            "announcesAvailability": False,
            "publicChannel": "pending",
            "testDestination": str(destination.resolve()),
            "platformsPolicy": {"source": "packaging/platforms.json", "schema": "hdb303-platforms/1"},
            "tools": tools,
            "entries": [entry],
        }
    catalog["entries"] = sorted(
        catalog["entries"],
        key=lambda e: (str(e.get("version")), str((e.get("platform") or {}).get("id"))),
    )
    catalog_path.write_text(json.dumps(catalog, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(
        "HDB421-STAGE-PASS "
        f"channel=staging kind=test-destination published=false announces=false "
        f"version={entry['version']} revision={entry['revision']} "
        f"platform={entry['platform']['id']} target={entry['platform']['targetTriple']} "
        f"tarball_sha256={tarball_sha} manifest_sha256={package_manifest_sha} "
        f"catalog_sha256={sha256_file(catalog_path)} destination={destination.resolve()} "
        f"idempotent={'yes' if idempotent else 'no'}"
    )
    print(
        "nota: destino de prueba de staging; el canal publico sigue pendiente y "
        "esta prueba no anuncia disponibilidad publica"
    )
    return 0


def cmd_resolve(args):
    if args.channel == "public":
        fail(
            "public-channel-pending",
            "no public channel is published or authorized; only the staging test destination is registered",
        )
    catalog = load_staging_catalog(args.catalog)
    entry = resolve_entry(catalog, args.version, args.platform, args.channel)
    prov = entry.get("provenance") or {}
    experimental = (entry.get("platform") or {}).get("status") == "experimental"
    if args.json:
        print(json.dumps({
            "channel": catalog["channel"],
            "kind": catalog["kind"],
            "published": catalog["published"],
            "announcesAvailability": catalog["announcesAvailability"],
            "publicChannel": catalog.get("publicChannel", "pending"),
            "testDestination": catalog.get("testDestination"),
            "entry": entry,
        }, indent=2, sort_keys=True))
    else:
        print(
            "HDB421-RESOLVE-PASS "
            f"channel=staging kind=test-destination published=false announces=false public=pending "
            f"version={entry['version']} revision={entry['revision']} "
            f"label={entry['versionLabel']} platform={entry['platform']['id']} "
            f"target={entry['platform']['targetTriple']} status={entry['platform']['status']} "
            f"experimental={'yes' if experimental else 'no'} "
            f"glibc_required={entry['requirements']['glibcRequired']} "
            f"tarball={entry['tarball']['file']} tarball_sha256={entry['tarball']['sha256']} "
            f"manifest_sha256={entry['manifest']['sha256']} "
            f"provenance_issuer={prov.get('issuer')!r}"
        )
    return 0


def cmd_install(args):
    if args.channel == "public":
        fail(
            "public-channel-pending",
            "no public channel is published or authorized; only the staging test destination is registered",
        )
    if not args.expected_tarball_sha256 or not args.trust_pub or not args.trust_pin:
        fail(
            "trust-material-missing",
            "--expected-tarball-sha256, --trust-pub and --trust-pin are required trusted material",
        )
    catalog_path = Path(args.catalog)
    catalog = load_staging_catalog(catalog_path)
    catalog_dir = catalog_path.resolve().parent
    entry = resolve_entry(catalog, args.version, args.platform, args.channel)
    tarball_path, provenance_path, signature_path, sbom_path = require_paths(entry, catalog_dir)
    if not tarball_path.is_file():
        fail("tarball-missing", f"tarball not found: {tarball_path}")

    expected_tarball = args.expected_tarball_sha256.strip().lower()
    if not SHA256_HEX.match(expected_tarball):
        fail("trust-anchor-invalid", "expected tarball SHA-256 is not 64 hex characters")
    actual_tarball_sha = sha256_file(tarball_path)
    if actual_tarball_sha != expected_tarball:
        fail(
            "trusted-anchor-mismatch",
            f"tarball hashes to {actual_tarball_sha[:12]}... but the trusted anchor is {expected_tarball[:12]}...",
        )
    if actual_tarball_sha != (entry.get("tarball") or {}).get("sha256"):
        fail("catalog-digest-mismatch", "tarball differs from the resolved catalog digest")

    verified = verify_provenance_material(
        entry, catalog_dir, tarball_path, actual_tarball_sha, expected_tarball,
        args.trust_pub, args.trust_pin, expected_issuer=args.expected_issuer,
    )

    work = Path(tempfile.mkdtemp(prefix="hdb421-verify-"))
    try:
        safe_extract_tarball(tarball_path, work)
        manifest_path = work / "package-manifest.json"
        if not manifest_path.is_file():
            fail("manifest-missing", "tarball has no package-manifest.json")
        manifest_sha = sha256_file(manifest_path)
        if manifest_sha != (entry.get("manifest") or {}).get("sha256"):
            fail("catalog-digest-mismatch", "package manifest differs from the resolved catalog digest")
        if args.expected_manifest_sha256:
            expected_manifest = args.expected_manifest_sha256.strip().lower()
            if not SHA256_HEX.match(expected_manifest):
                fail("trust-anchor-invalid", "expected manifest SHA-256 is not 64 hex characters")
            if manifest_sha != expected_manifest:
                fail(
                    "trusted-anchor-mismatch",
                    f"package manifest hashes to {manifest_sha[:12]}... but the trusted anchor is {expected_manifest[:12]}...",
                )
        manifest = load_json(manifest_path, "manifest-unreadable", "package manifest")
        receipt_path = work / "build-receipt.json"
        if not receipt_path.is_file():
            fail("receipt-missing", "tarball has no build-receipt.json")
        receipt_sha = sha256_file(receipt_path)
        if receipt_sha != (entry.get("receipt") or {}).get("sha256"):
            fail("catalog-digest-mismatch", "build receipt differs from the resolved catalog digest")
        if (manifest.get("buildOnce") or {}).get("receiptSha256") != receipt_sha:
            fail("receipt-mismatch", "embedded receipt hash differs from manifest buildOnce")
        receipt = load_json(receipt_path, "receipt-unreadable", "build receipt")
        identity = _verify_manifest_identity(entry, manifest, receipt, args.version)
    finally:
        shutil.rmtree(work, ignore_errors=True)

    installer = Path(args.installer) if args.installer else catalog_dir / "install.sh"
    if not installer.is_file():
        fail("installer-missing", f"installer not found: {installer}")
    installer_sha = sha256_file(installer)
    if args.expected_installer_sha256 and installer_sha != args.expected_installer_sha256.strip().lower():
        fail(
            "installer-digest-mismatch",
            f"installer hashes to {installer_sha[:12]}... but the trusted anchor differs",
        )

    prov = entry.get("provenance") or {}
    print(
        "HDB421-VERIFY-PASS "
        f"channel=staging public=pending version={entry['version']} revision={entry['revision']} "
        f"platform={entry['platform']['id']} target={identity['targetTriple']} "
        f"glibc_required={identity['glibcRequired']} label={entry['versionLabel']} "
        f"tarball_sha256={actual_tarball_sha} manifest_sha256={manifest_sha} "
        f"receipt_sha256={receipt_sha} provenance=verified "
        f"issuer={verified['issuer']!r} root_fingerprint={verified['fingerprint']} "
        f"source_sha={verified['source_sha']} installer_sha256={installer_sha}"
    )

    env = dict(os.environ)
    env["HDB421_EXPECTED_MANIFEST_SHA256"] = manifest_sha
    proc = subprocess.run(
        ["sh", str(installer), str(tarball_path), str(args.prefix)],
        env=env, check=False,
    )
    if proc.returncode != 0:
        fail("install-failed", f"installer exited {proc.returncode}")

    print(
        "HDB421-PASS install "
        f"channel=staging public=pending version={entry['version']} revision={entry['revision']} "
        f"label={entry['versionLabel']} platform={entry['platform']['id']} "
        f"manifest_sha256={manifest_sha} tarball_sha256={actual_tarball_sha} "
        f"provenance=verified public_announced=no"
    )
    return 0


def _verify_manifest_identity(entry, manifest, receipt, version):
    if manifest.get("product") != "hodei-boards":
        fail("identity-mismatch", f"unexpected product {manifest.get('product')!r}")
    if manifest.get("version") != version or manifest.get("version") != entry.get("version"):
        fail("identity-mismatch", "manifest version differs from the requested version")
    if manifest.get("revision") != entry.get("revision") or manifest.get("profile") != "release":
        fail("identity-mismatch", "manifest revision/profile differs from the resolved identity")
    if manifest.get("sourceSha") != entry.get("sourceSha") or not SHA40.match(str(manifest.get("sourceSha") or "")):
        fail("identity-mismatch", "manifest source SHA differs from the resolved identity")
    plat = manifest.get("platform") or {}
    entry_plat = entry.get("platform") or {}
    if (
        plat.get("id") != entry_plat.get("id")
        or plat.get("targetTriple") != entry_plat.get("targetTriple")
        or plat.get("status") != entry_plat.get("status")
        or plat.get("status") == "not-announced"
    ):
        fail("identity-mismatch", "manifest platform differs from the resolved platform declaration")
    req = manifest.get("requirements") or {}
    entry_req = entry.get("requirements") or {}
    if (
        req.get("targetTriple") != entry_req.get("targetTriple")
        or req.get("glibcRequired") != entry_req.get("glibcRequired")
    ):
        fail("identity-mismatch", "manifest requirements differ from the resolved entry")
    if (
        receipt.get("version") != version
        or str(receipt.get("source_sha") or "")[:12] != entry.get("revision")
        or receipt.get("profile") != "release"
        or receipt.get("dirty") is not False
    ):
        fail("identity-mismatch", "build receipt version/revision/profile do not match the resolved identity")
    binary_entry = next(
        (e for e in (manifest.get("files") or []) if e.get("path") == "bin/hodei-boards"),
        None,
    )
    if binary_entry is None:
        fail("identity-mismatch", "package manifest does not list bin/hodei-boards")
    receipt_artifact_sha = (receipt.get("artifact") or {}).get("sha256")
    if (
        receipt_artifact_sha != binary_entry.get("sha256")
        or (manifest.get("buildOnce") or {}).get("artifactSha256") != binary_entry.get("sha256")
    ):
        fail("identity-mismatch", "receipt artifact hash differs from the packaged binary hash")
    return {
        "targetTriple": req.get("targetTriple"),
        "glibcRequired": req.get("glibcRequired"),
    }


def build_parser():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)

    p_stage = sub.add_parser("stage", help="build a staging test-destination catalog from a package")
    p_stage.add_argument("--package-dir", required=True)
    p_stage.add_argument("--tarball", required=True)
    p_stage.add_argument("--destination", required=True)
    p_stage.add_argument("--provenance", required=True)
    p_stage.add_argument("--signature", required=True)
    p_stage.add_argument("--trust-pub", required=True)
    p_stage.add_argument("--trust-pin", required=True)
    p_stage.add_argument("--build-receipt", default=None)
    p_stage.add_argument("--sbom", default=None)
    p_stage.add_argument("--channel", default="staging")
    p_stage.add_argument("--channels", default=str(default_channels_path()))
    p_stage.set_defaults(func=cmd_stage)

    p_resolve = sub.add_parser("resolve", help="resolve an artifact by version and platform")
    p_resolve.add_argument("--catalog", required=True)
    p_resolve.add_argument("--version", required=True)
    p_resolve.add_argument("--platform", required=True, help="platform id, target triple or os-arch")
    p_resolve.add_argument("--channel", default="staging")
    p_resolve.add_argument("--json", action="store_true")
    p_resolve.set_defaults(func=cmd_resolve)

    p_install = sub.add_parser("install", help="verify and install a resolved artifact into a prefix")
    p_install.add_argument("--catalog", required=True)
    p_install.add_argument("--version", required=True)
    p_install.add_argument("--platform", required=True)
    p_install.add_argument("--channel", default="staging")
    p_install.add_argument("--prefix", required=True)
    p_install.add_argument("--expected-tarball-sha256", default=None)
    p_install.add_argument("--trust-pub", default=None)
    p_install.add_argument("--trust-pin", default=None)
    p_install.add_argument("--expected-manifest-sha256", default=None)
    p_install.add_argument("--expected-issuer", default=None)
    p_install.add_argument("--expected-installer-sha256", default=None)
    p_install.add_argument("--installer", default=None)
    p_install.set_defaults(func=cmd_install)
    return parser


def main(argv=None):
    parser = build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as exc:
        return int(exc.code) if exc.code else 0
    try:
        return args.func(args)
    except DistributionError as exc:
        print(f"HDB421-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
