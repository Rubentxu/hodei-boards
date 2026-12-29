#!/usr/bin/env python3
"""Publish an immutable candidate to the staging registry (HDB-296).

The publisher principal (pull+push token scoped to the ``hdb296/*``
prefix, enforced by the registry through
``scripts/staging_token_server.py``) uploads every artifact blob
by digest, puts one OCI manifest per component under the immutable
version tag, and finally puts the signed candidate index under
``<prefix>/index:<version>``. The index binds, per component, the
blob digest and manifest digest to the HDB-291 provenance, its
Sigstore bundle, the SBOM, the build-once (HDB-279) receipt and
the pinned exercise trust root, plus the OCI image manifest digest
when an image was pushed with ``podman push`` beforehand.

Immutability semantics, checked before any manifest is written:

- same version + same digests: idempotent no-op (``HDB296-NOOP``),
  exit 0. Blob uploads are digest-addressed, so re-uploading a
  missing blob of the same digest is also safe;
- same version + different digest (artifact, image or receipt):
  abort with ``reason=version-conflict`` before any tag moves;
- an existing component tag with a different digest likewise
  aborts, so a half-published candidate can never be silently
  repointed.

The index itself is signed with ``cosign sign-blob`` (empty
Sigstore config, no network, the HDB-291 exercise pattern) under
the pinned exercise key pair declared by ``--trust-pub`` /
``--trust-pin``; the private key must live outside the repository
and the derived public key must hash to the pinned fingerprint,
or publishing aborts before signing. The index bundle rides as
the second layer of the index manifest, so a consumer needs no
side channel to locate the signature.

Per-platform declaration (HDB-303): the index stamps a snapshot of
``packaging/platforms.json`` for every platform the candidate
provides (derived from the build receipt target triple, override
with repeated ``--platform-id``; policy file via
``--platforms-file``). An undeclared target triple aborts before
anything is written. The snapshot is policy metadata inside the
signed bytes — identity (the NOOP/conflict map) stays the artifact
digests, receipt, source SHA and trust root — and the channel
guard in ``scripts/promote_channel.py`` refuses to place a
candidate whose declared platforms are not all supported with a
registered native test into ``stable``.

``gc`` mode implements the cleanup policy
(``compat/evidence/hdb-296/cleanup-policy.md``): indexes, receipts
and provenances of retained versions are never removed; only
blobs not referenced by any retained index (including the image
config/layer digests reachable from a referenced image manifest)
are deleted through the registry API. If any retained index cannot
be read, GC aborts having deleted nothing.

Exit codes: 0 published/no-op/GC done, 1 fail-closed rejection
(``HDB296-FAIL reason=...``), 2 tool/usage error.
"""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from platform_guard import (  # noqa: E402
    PlatformError,
    default_platforms_path,
    derive_platform_ids,
    load_platforms,
    snapshot_for,
)
from staging_client import (  # noqa: E402
    EMPTY_CONFIG_BYTES,
    RegistryClient,
    RegistryError,
    digest_of,
    empty_config_descriptor,
    load_token_file,
)

MANIFEST_MEDIA = "application/vnd.oci.image.manifest.v1+json"
INDEX_MEDIA = "application/vnd.oci.image.index.v1+json"
KINDS = {
    "package-tarball": ("package", "application/vnd.hodei-boards.package.v1.tar+gzip"),
    "npm-tarball": ("sdk", "application/vnd.hodei-boards.sdk.v1.tar+gzip"),
    "helm-chart": ("chart", "application/vnd.oci.image.layer.v1.tar+gzip"),
    "oci-image-descriptor": ("image-descriptor", "application/json"),
    "release-binary": ("binary", "application/vnd.oci.image.layer.v1.tar"),
    "generic": ("generic", "application/octet-stream"),
}
INDEX_SCHEMA = "hdb296-staging-index/1"


class PublishError(Exception):
    def __init__(self, reason, detail):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail


def repo_root():
    return Path(__file__).resolve().parent.parent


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
        raise PublishError(reason, f"cannot read {what}: {exc}") from exc


def parse_artifact_spec(spec):
    """kind=artifact:provenance:bundle:sbom[:artifact_bundle]"""
    kind, sep, rest = spec.partition("=")
    if not sep or kind not in KINDS:
        raise PublishError(
            "artifact-spec-invalid",
            f"artifact spec {spec[:40]!r} must start with one of {sorted(KINDS)}",
        )
    parts = rest.split(":")
    if len(parts) not in (4, 5):
        raise PublishError(
            "artifact-spec-invalid",
            "artifact spec needs artifact:provenance:bundle:sbom paths",
        )
    return kind, parts


def tail(text, limit=300):
    flat = " ".join((text or "").split())
    return flat[-limit:] if len(flat) > limit else flat


def cosign_env():
    env = dict(os.environ)
    env.setdefault("COSIGN_PASSWORD", "")
    return env


def sign_index_bytes(cosign_key, pubkey_path, pin_path, index_bytes):
    """Sign index bytes; return the Sigstore bundle bytes."""
    repo = repo_root()
    key = Path(cosign_key)
    if not key.is_file():
        raise PublishError("signer-key-missing", "signing key file not found")
    try:
        key.resolve().relative_to(repo)
        raise PublishError(
            "key-inside-repo",
            "private signing key must live outside the repository; refusing",
        )
    except ValueError:
        pass
    cosign = shutil.which("cosign")
    if not cosign:
        raise PublishError("cosign-missing", "cosign not found on PATH")
    derived = subprocess.run(
        [cosign, "public-key", "--key", str(key)],
        env=cosign_env(), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, timeout=120, check=False,
    )
    if derived.returncode != 0:
        raise PublishError(
            "signing-failed", f"cosign public-key failed: {tail(derived.stderr)}"
        )
    pin = load_json(pin_path, "pin-unreadable", "trust-root pin")
    fingerprint = hashlib.sha256(derived.stdout.encode()).hexdigest()
    pinned_file = hashlib.sha256(Path(pubkey_path).read_bytes()).hexdigest()
    if fingerprint != pinned_file or fingerprint != pin.get("public_key_sha256"):
        raise PublishError(
            "signer-pin-mismatch",
            "signing key does not derive to the pinned trust root",
        )
    with tempfile.TemporaryDirectory(prefix="hdb296-sign-") as tmp:
        tmp = Path(tmp)
        config = tmp / "signing-config.json"
        proc = subprocess.run(
            [cosign, "signing-config", "create", "--out", str(config)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            timeout=60, check=False,
        )
        if proc.returncode != 0:
            raise PublishError(
                "signing-failed", f"signing-config create failed: {tail(proc.stderr)}"
            )
        target = tmp / "index.json"
        target.write_bytes(index_bytes)
        bundle = tmp / "index.json.bundle.json"
        proc = subprocess.run(
            [cosign, "sign-blob", "--key", str(key),
             "--signing-config", str(config),
             "--bundle", str(bundle), "--yes", str(target)],
            env=cosign_env(), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, timeout=300, check=False,
        )
        if proc.returncode != 0 or not bundle.is_file():
            raise PublishError(
                "signing-failed", f"cosign sign-blob failed: {tail(proc.stderr)}"
            )
        return bundle.read_bytes()


def prepare_artifacts(client, prefix, specs, build_receipt_path):
    """Validate every signed artifact set; return index-ready entries."""
    receipt_path = Path(build_receipt_path)
    if not receipt_path.is_file():
        raise PublishError("build-receipt-missing", "build receipt not found")
    receipt_digest = digest_of(receipt_path.read_bytes())
    receipt = load_json(receipt_path, "build-receipt-unreadable", "build receipt")
    meta_repo = f"{prefix}/meta"
    entries = []
    for spec in specs:
        kind, parts = parse_artifact_spec(spec)
        artifact_path, provenance_path, bundle_path, sbom_path = (
            Path(p) for p in parts[:4]
        )
        artifact_bundle_path = Path(parts[4]) if len(parts) == 5 else None
        for label, path in (
            ("artifact", artifact_path),
            ("provenance", provenance_path),
            ("signature bundle", bundle_path),
            ("SBOM", sbom_path),
        ):
            if not path.is_file():
                raise PublishError(f"{label.replace(' ', '-')}-missing", f"{path.name} not found")
        if artifact_bundle_path is not None and not artifact_bundle_path.is_file():
            raise PublishError("artifact-bundle-missing", f"{artifact_bundle_path.name} not found")
        provenance = load_json(provenance_path, "provenance-unreadable", "provenance")
        declared = ((provenance.get("artifact") or {}).get("sha256") or "")
        blob_digest = digest_of(artifact_path.read_bytes())
        if declared != blob_digest.removeprefix("sha256:"):
            raise PublishError(
                "artifact-provenance-mismatch",
                f"{artifact_path.name} hashes to {blob_digest[:19]}... but its "
                "signed provenance declares a different digest",
            )
        sbom_digest = digest_of(sbom_path.read_bytes())
        declared_sbom = ((provenance.get("sbom") or {}).get("sha256") or "")
        if declared_sbom and sbom_digest.removeprefix("sha256:") != declared_sbom:
            raise PublishError(
                "sbom-provenance-mismatch",
                f"SBOM for {artifact_path.name} does not hash to the provenance digest",
            )
        bound_receipt = ((provenance.get("build_receipt") or {}).get("file_sha256") or "")
        if bound_receipt and bound_receipt != receipt_digest.removeprefix("sha256:"):
            raise PublishError(
                "receipt-provenance-mismatch",
                f"provenance for {artifact_path.name} binds a different build receipt",
            )
        suffix, media_type = KINDS[kind]
        entry = {
            "kind": kind,
            "name": provenance.get("artifact", {}).get("name") or artifact_path.name,
            "repo": f"{prefix}/{suffix}",
            "media_type": media_type,
            "blob_digest": blob_digest,
            "blob_size": artifact_path.stat().st_size,
            "manifest_digest": None,
            "_paths": {
                "artifact": artifact_path,
                "provenance": provenance_path,
                "bundle": bundle_path,
                "sbom": sbom_path,
                "artifact_bundle": artifact_bundle_path,
            },
        }
        entries.append(entry)
    entries.sort(key=lambda e: e["kind"])
    if len({e["kind"] for e in entries}) != len(entries):
        raise PublishError("artifact-spec-invalid", "duplicate artifact kind in candidate")
    return entries, receipt, receipt_digest, meta_repo


def upload_ref(client, repo, path):
    data = Path(path).read_bytes()
    digest = client.upload_blob(repo, data)
    return {"repo": repo, "digest": digest, "size": len(data)}


def semantic_map(index):
    """The digest map whose equality makes a retry a no-op."""
    result = {
        e["kind"]: (e.get("blob") or {}).get("digest") for e in index.get("artifacts") or []
    }
    image = index.get("image") or {}
    result["__image__"] = image.get("manifest_digest")
    receipt = index.get("build_receipt") or {}
    result["__receipt__"] = receipt.get("digest")
    result["__source_sha__"] = index.get("source_sha")
    result["__trust__"] = (index.get("trust") or {}).get("public_key_sha256")
    return result


def load_existing_index(client, prefix, version):
    """Parsed index behind the version tag, or None when absent."""
    index_repo = f"{prefix}/index"
    if client.head_manifest_digest(index_repo, version) is None:
        return None
    manifest_bytes, _digest, _mt = client.get_manifest(index_repo, version)
    manifest = json.loads(manifest_bytes.decode("utf-8"))
    layers = manifest.get("layers") or []
    if not layers:
        raise PublishError("index-invalid", "index manifest has no layers")
    index_bytes = client.download_blob(index_repo, layers[0]["digest"])
    return json.loads(index_bytes.decode("utf-8"))


def manifest_bytes(artifact_type, layer_media, layer_digest, layer_size, extra_layers=()):
    manifest = {
        "schemaVersion": 2,
        "mediaType": MANIFEST_MEDIA,
        "artifactType": artifact_type,
        "config": empty_config_descriptor(),
        "layers": [
            {"mediaType": layer_media, "digest": layer_digest, "size": layer_size},
            *extra_layers,
        ],
    }
    return json.dumps(manifest, sort_keys=True, separators=(",", ":")).encode()


def publish(args):
    username, password = load_token_file(args.token_file, repo_root())
    client = RegistryClient(args.staging_url, username, password)
    prefix = args.prefix.rstrip("/")
    pin = load_json(args.trust_pin, "pin-unreadable", "trust-root pin")
    pubkey_sha = sha256_file(args.trust_pub)
    if pubkey_sha != pin.get("public_key_sha256"):
        raise PublishError(
            "pin-invalid", "trust public key does not hash to the pinned fingerprint"
        )
    entries, receipt, receipt_digest, meta_repo = prepare_artifacts(
        client, prefix, args.artifact, args.build_receipt
    )
    try:
        platforms_doc = load_platforms(
            args.platforms_file or default_platforms_path()
        )
        platform_ids = args.platform_id or derive_platform_ids(platforms_doc, receipt)
        platforms_snapshot = snapshot_for(platforms_doc, platform_ids)
    except PlatformError as exc:
        raise PublishError(exc.reason, exc.detail) from exc
    candidate = {e["kind"]: e["blob_digest"] for e in entries}
    candidate["__image__"] = args.oci_image_manifest_digest
    candidate["__receipt__"] = receipt_digest
    candidate["__source_sha__"] = str(receipt.get("source_sha") or "").lower()
    candidate["__trust__"] = pubkey_sha

    existing = load_existing_index(client, prefix, args.version)
    if existing is not None:
        if semantic_map(existing) != candidate:
            raise PublishError(
                "version-conflict",
                f"version {args.version} already exists in staging with "
                "different digests; refusing to repoint an immutable version",
            )
        # Idempotent retry: restore any missing blob of the same digest,
        # move no tag, sign nothing.
        upload_ref(client, meta_repo, args.build_receipt)
        upload_ref(client, meta_repo, args.trust_pub)
        upload_ref(client, meta_repo, args.trust_pin)
        for entry in entries:
            paths = entry["_paths"]
            client.upload_blob(entry["repo"], paths["artifact"].read_bytes())
            upload_ref(client, meta_repo, paths["provenance"])
            upload_ref(client, meta_repo, paths["bundle"])
            upload_ref(client, meta_repo, paths["sbom"])
            if paths["artifact_bundle"] is not None:
                upload_ref(client, meta_repo, paths["artifact_bundle"])
        _b, index_digest, _t = client.get_manifest(f"{prefix}/index", args.version)
        print(
            f"HDB296-NOOP version={args.version} index_manifest={index_digest} "
            "retry-identical=true"
        )
        return 0

    if args.oci_image_manifest_digest:
        try:
            client.get_manifest(f"{prefix}/image", args.oci_image_manifest_digest)
        except RegistryError as exc:
            raise PublishError(
                "image-manifest-missing",
                f"image manifest {args.oci_image_manifest_digest} not found in "
                f"{prefix}/image (push the image with podman push first): {exc.detail}",
            ) from exc

    build_ref = upload_ref(client, meta_repo, args.build_receipt)
    trust = {
        "issuer": pin.get("issuer"),
        "public_key_sha256": pubkey_sha,
        "pubkey": upload_ref(client, meta_repo, args.trust_pub),
        "pin": upload_ref(client, meta_repo, args.trust_pin),
    }
    index_artifacts = []
    for entry in entries:
        paths = entry["_paths"]
        client.upload_blob(entry["repo"], EMPTY_CONFIG_BYTES)
        client.upload_blob(entry["repo"], paths["artifact"].read_bytes())
        clean = {
            "kind": entry["kind"],
            "name": entry["name"],
            "repo": entry["repo"],
            "media_type": entry["media_type"],
            "blob": {"digest": entry["blob_digest"], "size": entry["blob_size"]},
            "provenance": upload_ref(client, meta_repo, paths["provenance"]),
            "signature": upload_ref(client, meta_repo, paths["bundle"]),
            "sbom": upload_ref(client, meta_repo, paths["sbom"]),
        }
        if paths["artifact_bundle"] is not None:
            clean["artifact_signature"] = upload_ref(
                client, meta_repo, paths["artifact_bundle"]
            )
        body = manifest_bytes(
            entry["media_type"], entry["media_type"],
            entry["blob_digest"], entry["blob_size"],
        )
        new_digest = digest_of(body)
        current = client.head_manifest_digest(entry["repo"], args.version)
        if current is not None and current != new_digest:
            raise PublishError(
                "version-conflict",
                f"component {entry['kind']} tag {args.version} already points "
                f"to {current}; refusing to repoint",
            )
        if current is None:
            client.put_manifest(entry["repo"], args.version, body, MANIFEST_MEDIA)
        clean["manifest_digest"] = new_digest
        clean["manifest_tag"] = args.version
        index_artifacts.append(clean)

    index = {
        "schema": INDEX_SCHEMA,
        "version": args.version,
        "source_sha": str(receipt.get("source_sha") or "").lower(),
        "build_receipt": build_ref,
        "trust": trust,
        "artifacts": index_artifacts,
        "platforms": platforms_snapshot,
    }
    if args.oci_image_manifest_digest:
        index["image"] = {
            "repo": f"{prefix}/image",
            "manifest_digest": args.oci_image_manifest_digest,
            "tag": args.version,
        }
    index_bytes = (json.dumps(index, indent=2, sort_keys=True) + "\n").encode()
    bundle_bytes = sign_index_bytes(
        args.cosign_key, args.trust_pub, args.trust_pin, index_bytes
    )
    index_repo = f"{prefix}/index"
    client.upload_blob(index_repo, EMPTY_CONFIG_BYTES)
    index_digest_blob = client.upload_blob(index_repo, index_bytes)
    bundle_digest = client.upload_blob(index_repo, bundle_bytes)
    body = manifest_bytes(
        "application/vnd.hdb296.staging-index.v1",
        "application/json", index_digest_blob, len(index_bytes),
        extra_layers=[{
            "mediaType": "application/json",
            "digest": bundle_digest,
            "size": len(bundle_bytes),
        }],
    )
    new_digest = digest_of(body)
    current = client.head_manifest_digest(index_repo, args.version)
    if current is not None and current != new_digest:
        raise PublishError(
            "version-conflict",
            f"index tag {args.version} already points to {current}; refusing",
        )
    if current is None:
        client.put_manifest(index_repo, args.version, body, MANIFEST_MEDIA)
    summary = ",".join(
        f"{e['kind']}={e['blob']['digest']}" for e in index_artifacts
    )
    print(
        f"HDB296-PASS publish version={args.version} index_manifest={new_digest} "
        f"artifacts={summary}"
    )
    return 0


def _manifest_digests(client, repo, ref):
    """Config+layer digests reachable from one manifest (index-aware)."""
    body, _digest, _mt = client.get_manifest(repo, ref)
    manifest = json.loads(body.decode("utf-8"))
    found = set()
    config = manifest.get("config") or {}
    if config.get("digest"):
        found.add(config["digest"])
    for layer in manifest.get("layers") or []:
        if layer.get("digest"):
            found.add(layer["digest"])
    for child in manifest.get("manifests") or []:
        if child.get("digest"):
            found |= _manifest_digests(client, repo, child["digest"])
    return found


def collect_referenced(client, prefix):
    """Every blob digest referenced by a retained index. Raises on any gap."""
    index_repo = f"{prefix}/index"
    referenced = set()
    for tag in client.list_tags(index_repo):
        body, _digest, _mt = client.get_manifest(index_repo, tag)
        manifest = json.loads(body.decode("utf-8"))
        for layer in manifest.get("layers") or []:
            referenced.add(layer["digest"])
        config = manifest.get("config") or {}
        if config.get("digest"):
            referenced.add(config["digest"])
        index = load_existing_index(client, prefix, tag)
        if index is None:
            raise PublishError("gc-aborted", f"retained index {tag} vanished mid-GC")
        referenced.add(index["build_receipt"]["digest"])
        for ref in (index["trust"]["pubkey"], index["trust"]["pin"]):
            referenced.add(ref["digest"])
        for entry in index.get("artifacts") or []:
            referenced.add(entry["blob"]["digest"])
            for field in ("provenance", "signature", "sbom", "artifact_signature"):
                if entry.get(field):
                    referenced.add(entry[field]["digest"])
            referenced |= _manifest_digests(client, entry["repo"], entry["manifest_digest"])
            referenced.add(entry["manifest_digest"])
        image = index.get("image") or {}
        if image.get("manifest_digest"):
            referenced |= _manifest_digests(
                client, image["repo"], image["manifest_digest"]
            )
            referenced.add(image["manifest_digest"])
    return referenced


def run_gc(args):
    username, password = load_token_file(args.token_file, repo_root())
    client = RegistryClient(args.staging_url, username, password)
    prefix = args.prefix.rstrip("/")
    storage = Path(args.storage_dir)
    blobs_root = storage / "docker" / "registry" / "v2" / "blobs" / "sha256"
    if not blobs_root.is_dir():
        raise PublishError(
            "gc-aborted", f"registry blob storage not found under {storage}"
        )
    # Fail closed: compute the full referenced set before deleting anything.
    try:
        referenced = collect_referenced(client, prefix)
    except (RegistryError, PublishError, KeyError, json.JSONDecodeError) as exc:
        raise PublishError(
            "gc-aborted", f"cannot read every retained index; deleted nothing: {exc}"
        ) from exc
    enumerated = set()
    for shard in blobs_root.iterdir():
        if shard.is_dir():
            for entry in shard.iterdir():
                # Storage layout: blobs/sha256/<2>/<full-digest>/data
                if entry.is_dir() or entry.is_file() or entry.is_symlink():
                    enumerated.add(f"sha256:{entry.name}")
    repos_root = storage / "docker" / "registry" / "v2" / "repositories" / prefix
    repos = [f"{prefix}/{p.name}" for p in repos_root.iterdir() if p.is_dir()] if repos_root.is_dir() else []
    if not repos:
        repos = [f"{prefix}/meta", f"{prefix}/index"]
    deleted = []
    for digest in sorted(enumerated - referenced):
        removed = False
        for repo in repos:
            try:
                if client.delete_blob(repo, digest):
                    removed = True
            except RegistryError:
                continue
        if removed:
            deleted.append(digest)
    kept = len(enumerated) - len(deleted)
    print(
        f"HDB296-GC deleted={len(deleted)} kept_blobs={kept} "
        f"referenced={len(referenced)} digests={','.join(deleted)[:400]}"
    )
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="mode", required=True)
    pub = sub.add_parser("publish")
    pub.add_argument("--staging-url", required=True)
    pub.add_argument("--prefix", default="hdb296")
    pub.add_argument("--version", required=True)
    pub.add_argument("--token-file", required=True)
    pub.add_argument("--build-receipt", required=True)
    pub.add_argument("--artifact", action="append", required=True,
                     help="kind=artifact:provenance:bundle:sbom[:artifact_bundle]")
    pub.add_argument("--oci-image-manifest-digest", default=None)
    pub.add_argument("--platforms-file", default=None,
                     help="platforms policy JSON (default: packaging/platforms.json)")
    pub.add_argument("--platform-id", action="append", default=None,
                     help="platform id this candidate provides (repeatable; "
                          "default: derived from the build receipt target)")
    pub.add_argument("--trust-pub", required=True)
    pub.add_argument("--trust-pin", required=True)
    pub.add_argument("--cosign-key", required=True)
    gc = sub.add_parser("gc")
    gc.add_argument("--staging-url", required=True)
    gc.add_argument("--prefix", default="hdb296")
    gc.add_argument("--token-file", required=True)
    gc.add_argument("--storage-dir", required=True,
                    help="host directory mounted as the registry storage root")
    args = parser.parse_args(argv)
    try:
        if args.mode == "gc":
            return run_gc(args)
        return publish(args)
    except PublishError as exc:
        print(f"HDB296-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    except RegistryError as exc:
        print(f"HDB296-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    except OSError as exc:
        print(f"HDB296-TOOL-FAIL detail={exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
