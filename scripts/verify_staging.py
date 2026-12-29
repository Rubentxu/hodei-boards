#!/usr/bin/env python3
"""Consumer-side verification of a staging candidate (HDB-296).

The second principal: a separate process holding only the
pull-scoped consumer token (the registry token server grants it
no ``push`` action, so it cannot write to staging at all). It
downloads the candidate index by version tag or by manifest
digest, verifies the index signature against the pinned trust
root with ``cosign verify-blob`` (offline: Rekor/timestamp
thresholds 0, no third-party contact; the only network use is
HTTP to the local staging registry), then downloads every
referenced blob by digest and checks:

- the index manifest digest and every blob digest/size;
- the pinned fingerprint of the trust public key and the issuer
  declared by the index;
- per artifact, the HDB-291 provenance through the real
  ``scripts/verify_provenance.py`` (artifact digest, SBOM digest,
  bundle signature over the provenance, issuer and root);
- the build-once receipt digest bound by each provenance;
- tarball integrity: gzip/tar readable, no absolute or escaping
  members, and for the release package the internal per-file
  SHA-256 manifest cross-checked against the tar members;
- optionally, a real ``podman pull`` of the OCI image by digest
  with the consumer credentials (``--pull-image-authfile``).

Any missing signature bundle, missing blob, digest mismatch or
signature rejection aborts with ``HDB296-VERIFY-FAIL
reason=...``. Exit codes: 0 verified, 1 verification failure,
2 tool/usage error.
"""

import argparse
import hashlib
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.parse
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from staging_client import RegistryClient, RegistryError, load_token_file  # noqa: E402

INDEX_SCHEMA = "hdb296-staging-index/1"
SHA256_HEX = re.compile(r"^[0-9a-f]{64}$")


class VerifyError_(Exception):
    def __init__(self, reason, detail):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail


def repo_root():
    return Path(__file__).resolve().parent.parent


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def tail(text, limit=300):
    flat = " ".join((text or "").split())
    return flat[-limit:] if len(flat) > limit else flat


def load_json_bytes(data, reason, what):
    try:
        return json.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise VerifyError_(reason, f"cannot parse {what}: {exc}") from exc


def download_ref(client, ref, what):
    try:
        return client.download_blob(ref["repo"], ref["digest"])
    except RegistryError as exc:
        if exc.status == 404:
            reason = "signature-missing" if "signature" in what else "blob-missing"
            raise VerifyError_(
                reason, f"{what} {ref['digest']} not found in {ref['repo']}"
            ) from exc
        raise VerifyError_(exc.reason, exc.detail) from exc


def verify_index_signature(pubkey, pin_path, index, index_bytes, bundle_bytes):
    pin = load_json_bytes(Path(pin_path).read_bytes(), "pin-unreadable", "trust pin")
    expected = pin.get("public_key_sha256") or ""
    if not SHA256_HEX.match(expected):
        raise VerifyError_("pin-invalid", "pin public_key_sha256 is not SHA-256 hex")
    actual = hashlib.sha256(Path(pubkey).read_bytes()).hexdigest()
    if actual != expected:
        raise VerifyError_(
            "root-fingerprint-mismatch",
            "public key fingerprint does not match the pinned trust root",
        )
    trust = index.get("trust") or {}
    if trust.get("public_key_sha256") != expected:
        raise VerifyError_(
            "index-trust-mismatch",
            "index was not issued under the pinned trust root",
        )
    cosign = shutil.which("cosign")
    if not cosign:
        raise VerifyError_("cosign-missing", "cosign not found on PATH")
    with tempfile.TemporaryDirectory(prefix="hdb296-verify-") as tmp:
        tmp = Path(tmp)
        target = tmp / "index.json"
        target.write_bytes(index_bytes)
        bundle = tmp / "index.json.bundle.json"
        bundle.write_bytes(bundle_bytes)
        proc = subprocess.run(
            [cosign, "verify-blob", "--key", str(pubkey),
             "--bundle", str(bundle),
             "--rekor-threshold=0", "--timestamp-threshold=0", str(target)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            timeout=180, check=False,
        )
    if proc.returncode != 0:
        raise VerifyError_(
            "index-signature-invalid",
            f"cosign verify-blob rejected the index bundle: {tail(proc.stderr or proc.stdout)}",
        )
    return pin


def check_tarball(kind, name, data):
    """Tar integrity; returns a short evidence string."""
    try:
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tar:
            members = tar.getmembers()
            for member in members:
                if member.name.startswith("/") or ".." in Path(member.name).parts:
                    raise VerifyError_(
                        "tarball-unsafe-member", f"{name} holds unsafe member {member.name!r}"
                    )
            if kind == "package-tarball":
                manifest_raw = None
                manifest_name = None
                hashes = {}
                for member in members:
                    if not member.isfile():
                        continue
                    extracted = tar.extractfile(member)
                    if extracted is None:
                        continue
                    content = extracted.read()
                    hashes[member.name] = sha256_bytes(content)
                    if Path(member.name).name == "package-manifest.json":
                        manifest_raw = content
                        manifest_name = member.name
                if manifest_raw is None:
                    raise VerifyError_(
                        "tarball-manifest-missing", f"{name} has no package-manifest.json"
                    )
                manifest = load_json_bytes(
                    manifest_raw, "tarball-manifest-invalid", "package manifest"
                )
                files = manifest.get("files") or []
                for entry in files:
                    if hashes.get(entry.get("path")) != entry.get("sha256"):
                        raise VerifyError_(
                            "tarball-manifest-mismatch",
                            f"{name} member {entry.get('path')!r} does not hash "
                            "to the package manifest",
                        )
                return f"package-manifest-ok files={len(files)} manifest_member={manifest_name}"
            if kind == "helm-chart":
                chart = None
                for member in members:
                    if Path(member.name).name == "Chart.yaml" and member.isfile():
                        extracted = tar.extractfile(member)
                        chart = extracted.read().decode("utf-8", "replace") if extracted else ""
                        break
                if chart is None:
                    raise VerifyError_("chart-missing", f"{name} has no Chart.yaml")
                version = re.search(r"^version:\s*(\S+)", chart, re.M)
                return f"chart-ok members={len(members)} chart_version={version.group(1) if version else '?'}"
            return f"tar-ok members={len(members)}"
    except tarfile.TarError as exc:
        raise VerifyError_("tarball-corrupt", f"{name} is not a readable tarball: {exc}") from exc


def verify_provenance_cli(artifact_path, provenance_path, bundle_path, sbom_path, pubkey, pin_path):
    verify = repo_root() / "scripts" / "verify_provenance.py"
    proc = subprocess.run(
        [sys.executable, str(verify),
         "--artifact", str(artifact_path),
         "--provenance", str(provenance_path),
         "--signature", str(bundle_path),
         "--pubkey", str(pubkey), "--pin", str(pin_path),
         "--sbom", str(sbom_path)],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        timeout=300, check=False,
    )
    if proc.returncode != 0:
        detail = tail(proc.stderr or proc.stdout)
        raise VerifyError_(
            "provenance-invalid",
            f"verify_provenance rejected {provenance_path.name}: {detail}",
        )


def verify(args):
    username, password = load_token_file(args.token_file, repo_root())
    client = RegistryClient(args.staging_url, username, password)
    prefix = args.prefix.rstrip("/")
    index_repo = f"{prefix}/index"
    ref = args.index_manifest_digest or args.version
    try:
        manifest_bytes, manifest_digest, _mt = client.get_manifest(index_repo, ref)
    except RegistryError as exc:
        raise VerifyError_(
            "index-missing", f"index manifest {ref} not found in {index_repo}: {exc.detail}"
        ) from exc
    if args.index_manifest_digest and manifest_digest != args.index_manifest_digest:
        raise VerifyError_(
            "index-digest-mismatch",
            f"served index manifest {manifest_digest} != requested {args.index_manifest_digest}",
        )
    manifest = load_json_bytes(manifest_bytes, "index-invalid", "index manifest")
    layers = manifest.get("layers") or []
    if len(layers) < 2:
        raise VerifyError_(
            "signature-missing", "index manifest carries no signature bundle layer"
        )
    index_bytes = download_ref(client, {"repo": index_repo, "digest": layers[0]["digest"]}, "index")
    bundle_bytes = download_ref(client, {"repo": index_repo, "digest": layers[1]["digest"]}, "index signature")
    index = load_json_bytes(index_bytes, "index-invalid", "candidate index")
    if index.get("schema") != INDEX_SCHEMA:
        raise VerifyError_("index-invalid", f"unexpected index schema {index.get('schema')!r}")
    if args.version and index.get("version") != args.version:
        raise VerifyError_(
            "index-version-mismatch",
            f"index version {index.get('version')!r} != requested {args.version!r}",
        )
    pin = verify_index_signature(args.pubkey, args.pin, index, index_bytes, bundle_bytes)
    if args.expected_issuer and (index.get("trust") or {}).get("issuer") != args.expected_issuer:
        raise VerifyError_("issuer-mismatch", "index issuer does not match --expected-issuer")

    out = Path(args.out_dir)
    out.mkdir(parents=True, exist_ok=True)
    receipt_bytes = download_ref(client, index["build_receipt"], "build receipt")
    if sha256_bytes(receipt_bytes) != index["build_receipt"]["digest"].removeprefix("sha256:"):
        raise VerifyError_("receipt-digest-mismatch", "build receipt does not hash to the index reference")
    receipt = load_json_bytes(receipt_bytes, "receipt-invalid", "build receipt")
    if str(receipt.get("source_sha") or "").lower() != str(index.get("source_sha") or "").lower():
        raise VerifyError_("receipt-source-mismatch", "build receipt source_sha != index source_sha")

    evidence = []
    for entry in index.get("artifacts") or []:
        kind = entry["kind"]
        _mb, served_manifest, _t = client.get_manifest(entry["repo"], entry["manifest_digest"])
        if served_manifest != entry["manifest_digest"]:
            raise VerifyError_(
                "manifest-digest-mismatch",
                f"{kind} manifest served as {served_manifest} != index {entry['manifest_digest']}",
            )
        blob_bytes = download_ref(client, {"repo": entry["repo"], "digest": entry["blob"]["digest"]}, f"{kind} blob")
        if len(blob_bytes) != entry["blob"]["size"]:
            raise VerifyError_("blob-size-mismatch", f"{kind} blob size != index")
        provenance_bytes = download_ref(client, entry["provenance"], f"{kind} provenance")
        signature_bytes = download_ref(client, entry["signature"], f"{kind} signature")
        sbom_bytes = download_ref(client, entry["sbom"], f"{kind} SBOM")
        provenance = load_json_bytes(provenance_bytes, "provenance-invalid", f"{kind} provenance")
        declared_name = ((provenance.get("artifact") or {}).get("name") or entry["name"])
        dest = out / declared_name
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(blob_bytes)
        tmp = out / f".{declared_name}.provenance.json"
        tmp.write_bytes(provenance_bytes)
        bundle_tmp = out / f".{declared_name}.bundle.json"
        bundle_tmp.write_bytes(signature_bytes)
        sbom_tmp = out / f".{declared_name}.sbom.json"
        sbom_tmp.write_bytes(sbom_bytes)
        verify_provenance_cli(dest, tmp, bundle_tmp, sbom_tmp, args.pubkey, args.pin)
        bound = ((provenance.get("build_receipt") or {}).get("file_sha256") or "")
        if bound and bound != sha256_bytes(receipt_bytes):
            raise VerifyError_(
                "receipt-provenance-mismatch",
                f"{kind} provenance binds a different build receipt",
            )
        note = ""
        if kind in ("package-tarball", "npm-tarball", "helm-chart"):
            note = check_tarball(kind, declared_name, blob_bytes)
        evidence.append(f"{kind}={entry['blob']['digest']} {note}".strip())

    image = index.get("image") or {}
    if image.get("manifest_digest"):
        _ib, served_image, _t = client.get_manifest(image["repo"], image["manifest_digest"])
        if served_image != image["manifest_digest"]:
            raise VerifyError_("image-digest-mismatch", "image manifest digest != index")
        evidence.append(f"oci-image={image['manifest_digest']}")
        if args.pull_image_authfile:
            host = urllib.parse.urlparse(args.staging_url).netloc
            pull_ref = f"{host}/{image['repo']}@{image['manifest_digest']}"
            proc = subprocess.run(
                ["podman", "pull", "--tls-verify=false",
                 "--authfile", str(args.pull_image_authfile), pull_ref],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                timeout=600, check=False,
            )
            if proc.returncode != 0:
                raise VerifyError_(
                    "image-pull-failed",
                    f"podman pull by digest failed for consumer: {tail(proc.stderr or proc.stdout)}",
                )
            evidence.append(f"oci-image-pulled={pull_ref}")

    print(
        f"HDB296-VERIFY-PASS version={index.get('version')} "
        f"index_manifest={manifest_digest} issuer={pin.get('issuer')} "
        f"checks={' | '.join(evidence)}"
    )
    return 0


def main(argv=None):
    repo = repo_root()
    security = repo / "security" / "signing"
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--staging-url", required=True)
    parser.add_argument("--prefix", default="hdb296")
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--version", default=None)
    group.add_argument("--index-manifest-digest", default=None)
    parser.add_argument("--token-file", required=True)
    parser.add_argument("--pubkey", default=str(security / "trust-root.pub"))
    parser.add_argument("--pin", default=str(security / "trust-root.json"))
    parser.add_argument("--expected-issuer", default=None)
    parser.add_argument("--out-dir", required=True)
    parser.add_argument("--pull-image-authfile", default=None,
                        help="podman authfile of the consumer, to really pull the image by digest")
    args = parser.parse_args(argv)
    try:
        return verify(args)
    except VerifyError_ as exc:
        print(f"HDB296-VERIFY-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    except RegistryError as exc:
        print(f"HDB296-VERIFY-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    except (KeyError, OSError) as exc:
        print(f"HDB296-VERIFY-TOOL-FAIL detail={exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
