#!/usr/bin/env python3
"""Offline consumer verification of signed provenance (HDB-291).

Checks, fail-closed and without any network access:

1. The pinned trust root: SHA-256 of the public key file equals
   ``public_key_sha256`` in the pin JSON (default
   ``security/signing/trust-root.json`` + ``trust-root.pub``).
   A different root fails here before anything else is trusted.
2. The provenance manifest declares that same fingerprint and
   the pinned issuer identity (and ``--expected-issuer`` when
   given), a well-formed source SHA and artifact digest.
3. The artifact bytes hash to the digest declared in the
   manifest. A substituted artifact fails here.
   ``--provenance-only`` skips exactly this step and declares
   it in its output (used by PipelineK against the committed
   evidence, whose artifact bytes live outside the repo).
4. ``cosign verify-blob`` validates the Sigstore bundle
   signature over the provenance file bytes against the pinned
   public key, with Rekor/timestamp thresholds set to 0 and an
   empty local signing basis: no transparency-log lookup, no
   Fulcio, no network. A tampered manifest or a bundle signed
   by a different key fails here.
5. When ``--sbom`` is given, the SBOM file hashes to the
   digest declared in the manifest.

Exit codes: 0 verified, 1 verification failure
(``HDB291-VERIFY-FAIL reason=...``), 2 tool/usage error
(missing cosign or unreadable inputs).
"""

import argparse
import hashlib
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

SHA40 = re.compile(r"^[0-9a-f]{40}$")
SHA256_HEX = re.compile(r"^[0-9a-f]{64}$")


class VerifyError(Exception):
    def __init__(self, reason, detail):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail


class ToolError(Exception):
    pass


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def tail(text, limit=300):
    flat = " ".join((text or "").split())
    return flat[-limit:] if len(flat) > limit else flat


def load_json(path, reason, what):
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise VerifyError(reason, f"cannot read {what}: {exc}") from exc


def default_repo():
    return Path(__file__).resolve().parent.parent


def verify(args):
    # 1. Pinned root.
    pin = load_json(args.pin, "pin-unreadable", "trust-root pin")
    expected_fp = pin.get("public_key_sha256") or ""
    if not SHA256_HEX.match(expected_fp):
        raise VerifyError("pin-invalid", "pin public_key_sha256 is not SHA-256 hex")
    pubkey = Path(args.pubkey)
    if not pubkey.is_file():
        raise ToolError(f"public key file not found: {pubkey}")
    actual_fp = sha256_file(pubkey)
    if actual_fp != expected_fp:
        raise VerifyError(
            "root-fingerprint-mismatch",
            f"public key fingerprint {actual_fp[:12]}... does not match "
            f"pinned root {expected_fp[:12]}...",
        )

    # 2. Provenance shape and declared identity/root.
    provenance_path = Path(args.provenance)
    provenance = load_json(provenance_path, "provenance-unreadable", "provenance manifest")
    if provenance.get("schema") != "hodei-boards-provenance/1":
        raise VerifyError(
            "provenance-invalid",
            f"unexpected schema {provenance.get('schema')!r}",
        )
    artifact = provenance.get("artifact") or {}
    declared_sha = artifact.get("sha256") or ""
    if not SHA256_HEX.match(declared_sha):
        raise VerifyError("provenance-invalid", "artifact sha256 is not SHA-256 hex")
    source_sha = str(provenance.get("source_sha") or "").lower()
    if not SHA40.match(source_sha):
        raise VerifyError("provenance-invalid", "source_sha is not a 40-hex commit")
    issuer = provenance.get("issuer") or {}
    if issuer.get("public_key_sha256") != expected_fp:
        raise VerifyError(
            "issuer-root-mismatch",
            "provenance was not issued under the pinned trust root",
        )
    pinned_issuer = pin.get("issuer")
    if pinned_issuer and issuer.get("identity") != pinned_issuer:
        raise VerifyError(
            "issuer-mismatch",
            f"declared issuer {issuer.get('identity')!r} != pinned {pinned_issuer!r}",
        )
    if args.expected_issuer and issuer.get("identity") != args.expected_issuer:
        raise VerifyError(
            "issuer-mismatch",
            f"declared issuer {issuer.get('identity')!r} != expected {args.expected_issuer!r}",
        )
    if not issuer.get("identity"):
        raise VerifyError("provenance-invalid", "provenance declares no issuer identity")

    # 3. Artifact digest (unless provenance-only, declared).
    digest_status = "NOT_CHECKED_PROVENANCE_ONLY"
    if not args.provenance_only:
        artifact_path = Path(args.artifact) if args.artifact else None
        if artifact_path is None or not artifact_path.is_file():
            raise ToolError("--artifact is required unless --provenance-only is given")
        actual_sha = sha256_file(artifact_path)
        if actual_sha != declared_sha:
            raise VerifyError(
                "artifact-digest-mismatch",
                f"artifact hashes to {actual_sha[:12]}... but the signed "
                f"manifest declares {declared_sha[:12]}...",
            )
        if artifact.get("name") and artifact_path.name != artifact["name"]:
            raise VerifyError(
                "artifact-name-mismatch",
                f"artifact file {artifact_path.name!r} != declared {artifact['name']!r}",
            )
        digest_status = "OK"

    # 4. SBOM digest, when supplied.
    if args.sbom:
        declared_sbom = ((provenance.get("sbom") or {}).get("sha256") or "")
        if sha256_file(args.sbom) != declared_sbom:
            raise VerifyError(
                "sbom-digest-mismatch",
                "SBOM file does not hash to the digest declared in the manifest",
            )

    # 5. Bundle signature over the provenance bytes, offline.
    cosign = shutil.which("cosign")
    if not cosign:
        raise ToolError("cosign not found on PATH")
    bundle = Path(args.signature)
    if not bundle.is_file():
        raise ToolError(f"signature bundle not found: {bundle}")
    proc = subprocess.run(
        [
            cosign, "verify-blob", "--key", str(pubkey),
            "--bundle", str(bundle),
            "--rekor-threshold=0", "--timestamp-threshold=0",
            str(provenance_path),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=180,
        check=False,
    )
    if proc.returncode != 0:
        raise VerifyError(
            "signature-invalid",
            f"cosign verify-blob rejected the bundle (rc={proc.returncode}): "
            f"{tail(proc.stderr or proc.stdout)}",
        )
    return {
        "issuer": issuer["identity"],
        "artifact_sha256": declared_sha,
        "source_sha": source_sha,
        "fingerprint": actual_fp,
        "digest_status": digest_status,
    }


def main(argv=None):
    repo = default_repo()
    security = repo / "security" / "signing"
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--artifact", default=None, help="artifact file to digest-check")
    parser.add_argument("--provenance", required=True, help="signed provenance JSON")
    parser.add_argument("--signature", required=True, help="Sigstore bundle JSON for the provenance")
    parser.add_argument("--pubkey", default=str(security / "trust-root.pub"), help="pinned public key")
    parser.add_argument("--pin", default=str(security / "trust-root.json"), help="trust-root pin JSON")
    parser.add_argument("--expected-issuer", default=None, help="required declared issuer identity")
    parser.add_argument("--sbom", default=None, help="optional SBOM file to digest-check")
    parser.add_argument(
        "--provenance-only",
        action="store_true",
        help="skip the artifact digest check (declared in output; signature/root/issuer still checked)",
    )
    args = parser.parse_args(argv)
    try:
        result = verify(args)
    except VerifyError as exc:
        print(f"HDB291-VERIFY-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    except ToolError as exc:
        print(f"HDB291-VERIFY-TOOL-FAIL detail={exc}", file=sys.stderr)
        return 2
    print(
        "HDB291-VERIFY-PASS "
        f"issuer={result['issuer']!r} artifact_sha256={result['artifact_sha256']} "
        f"source_sha={result['source_sha']} root_fingerprint={result['fingerprint']} "
        f"artifact_digest={result['digest_status']} offline=local-key-verify"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
