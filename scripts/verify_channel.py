#!/usr/bin/env python3
"""Anonymous (pull-only) consumer verification of a channel (HDB-300).

A separate process holding only the pull-scoped consumer credential
-- never the publisher credential, never the channel signing key --
in a clean context (the caller supplies a fresh output directory
and is expected to run it under a dead proxy; the only network use
is HTTP to the local staging registry). It:

1. resolves the channel tag (``stable`` by default) in
   ``<prefix>/channel`` to a channel manifest digest;
2. downloads the channel document and its cosign bundle by digest
   and verifies the bundle offline against the pinned channel
   public key (``cosign verify-blob``, thresholds 0);
3. walks the hash chain backwards through ``v<seq>`` manifests,
   verifying every movement signature and every
   ``previous_channel`` link, so history cannot be rewritten
   silently;
4. checks the resolved pointer has a registered approval in the
   document (the movement that last set this channel names an
   approval id that exists in the register with the same version
   and digest) and, for ``stable``, that the version is a final
   version with no prerelease/build suffix and that the candidate
   index's platform snapshot (HDB-303) declares only supported
   platforms with a registered native test — an experimental or
   not-announced platform behind ``stable`` is rejected here too,
   even if it somehow got promoted;
5. downloads the pointed candidate *by index manifest digest*
   through the real HDB-296 consumer lane
   (``scripts/verify_staging.py`` with the consumer credential):
   signed index, per-artifact provenances/SBOMs/build receipt and
   the exact artifact bytes are all re-verified there.

Any altered signature, broken chain, missing approval, non-final
stable version or candidate rejection aborts with
``HDB300-VERIFY-FAIL reason=...``. Exit codes: 0 verified,
1 verification failure, 2 tool/usage error.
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
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from platform_guard import evaluate_stable_guard  # noqa: E402
from promote_channel import CHANNEL_SCHEMA, FINAL_VERSION, channel_repo  # noqa: E402
from staging_client import RegistryClient, RegistryError, load_token_file  # noqa: E402

SHA256_HEX = re.compile(r"^[0-9a-f]{64}$")


class VerifyChannelError(Exception):
    def __init__(self, reason, detail):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail


def repo_root():
    return Path(__file__).resolve().parent.parent


def tail(text, limit=300):
    flat = " ".join((text or "").split())
    return flat[-limit:] if len(flat) > limit else flat


def verify_document_signature(doc, doc_bytes, bundle_bytes, pubkey, pin_path):
    pin = json.loads(Path(pin_path).read_bytes().decode("utf-8"))
    expected = pin.get("public_key_sha256") or ""
    if not SHA256_HEX.match(expected):
        raise VerifyChannelError("pin-invalid", "channel pin is not SHA-256 hex")
    actual = hashlib.sha256(Path(pubkey).read_bytes()).hexdigest()
    if actual != expected:
        raise VerifyChannelError(
            "root-fingerprint-mismatch", "channel public key does not match the pin"
        )
    if (doc.get("trust") or {}).get("public_key_sha256") != expected:
        raise VerifyChannelError(
            "channel-trust-mismatch", "channel document was not issued under the pinned root"
        )
    cosign = shutil.which("cosign")
    if not cosign:
        raise VerifyChannelError("cosign-missing", "cosign not found on PATH")
    with tempfile.TemporaryDirectory(prefix="hdb300-verify-") as tmp:
        tmp = Path(tmp)
        (tmp / "channel.json").write_bytes(doc_bytes)
        (tmp / "channel.json.bundle.json").write_bytes(bundle_bytes)
        proc = subprocess.run(
            [cosign, "verify-blob", "--key", str(pubkey),
             "--bundle", str(tmp / "channel.json.bundle.json"),
             "--rekor-threshold=0", "--timestamp-threshold=0",
             str(tmp / "channel.json")],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            timeout=180, check=False,
        )
    if proc.returncode != 0:
        raise VerifyChannelError(
            "channel-signature-invalid",
            f"cosign verify-blob rejected the channel bundle: {tail(proc.stderr or proc.stdout)}",
        )
    return pin


def download_document(client, repo, ref):
    """(doc, doc_bytes, manifest_digest) for a channel tag or digest ref."""
    try:
        body, manifest_digest, _mt = client.get_manifest(repo, ref)
    except RegistryError as exc:
        raise VerifyChannelError(
            "channel-missing", f"channel manifest {ref} not found in {repo}: {exc.detail}"
        ) from exc
    manifest = json.loads(body.decode("utf-8"))
    layers = manifest.get("layers") or []
    if len(layers) < 2:
        raise VerifyChannelError(
            "signature-missing", "channel manifest carries no signature bundle layer"
        )
    doc_bytes = client.download_blob(repo, layers[0]["digest"])
    bundle_bytes = client.download_blob(repo, layers[1]["digest"])
    doc = json.loads(doc_bytes.decode("utf-8"))
    if doc.get("schema") != CHANNEL_SCHEMA:
        raise VerifyChannelError(
            "channel-invalid", f"unexpected channel schema {doc.get('schema')!r}"
        )
    return doc, doc_bytes, bundle_bytes, manifest_digest


def walk_chain(client, prefix, doc, doc_bytes, bundle_bytes, pubkey, pin_path):
    """Verify the head signature, then every linked previous sequence."""
    verify_document_signature(doc, doc_bytes, bundle_bytes, pubkey, pin_path)
    repo = channel_repo(prefix)
    current_doc, current_bytes = doc, doc_bytes
    while int(current_doc.get("seq") or 0) > 1:
        link = current_doc.get("previous_channel") or {}
        prev_ref = f"v{int(current_doc['seq']) - 1}"
        prev_doc, prev_bytes, prev_bundle, prev_digest = download_document(
            client, repo, prev_ref
        )
        if link.get("manifest_digest") != prev_digest:
            raise VerifyChannelError(
                "chain-broken",
                f"seq {current_doc['seq']} links to {link.get('manifest_digest')} "
                f"but {prev_ref} serves {prev_digest}",
            )
        if link.get("document_sha256") != hashlib.sha256(prev_bytes).hexdigest():
            raise VerifyChannelError(
                "chain-broken", f"seq {current_doc['seq']} document hash link mismatch"
            )
        verify_document_signature(prev_doc, prev_bytes, prev_bundle, pubkey, pin_path)
        current_doc, current_bytes = prev_doc, prev_bytes
    if (current_doc.get("previous_channel") or None) not in (None,):
        raise VerifyChannelError("chain-broken", "seq 1 must have no previous channel")


def check_registered_approval(doc, channel, entry):
    approvals = {a.get("id"): a for a in doc.get("approvals") or []}
    field = f"to_{channel}"
    previous_field = f"from_{channel}"
    for movement in reversed(doc.get("history") or []):
        target = movement.get(field)
        previous = movement.get(previous_field) or {}
        # Only a movement that actually *sets* this channel counts; a
        # set-rc that leaves stable untouched must not shadow the
        # approval that originally established the stable pointer.
        if previous.get("index_manifest_digest") == entry.get("index_manifest_digest"):
            continue
        if target and target.get("index_manifest_digest") == entry.get("index_manifest_digest"):
            approval = approvals.get(movement.get("approval_id"))
            if not approval:
                raise VerifyChannelError(
                    "approval-missing",
                    f"movement seq {movement.get('seq')} names no registered approval",
                )
            if approval.get("version") != entry.get("version") or \
                    approval.get("index_manifest_digest") != entry.get("index_manifest_digest"):
                raise VerifyChannelError(
                    "approval-mismatch", "registered approval does not cover this pointer"
                )
            return movement, approval
    raise VerifyChannelError(
        "approval-missing", f"no movement in history sets {channel} to this digest"
    )


def check_stable_platforms(client, prefix, digest):
    """Reject a stable pointer whose candidate declares unsupported platforms.

    Reads the signed candidate index by digest (pull-only) and
    evaluates its stamped platform snapshot (HDB-303). Legacy
    indexes without a snapshot pass (linux/amd64 baseline).
    """
    index_repo = f"{prefix}/index"
    try:
        body, served, _mt = client.get_manifest(index_repo, digest)
    except RegistryError as exc:
        raise VerifyChannelError(
            "candidate-missing", f"candidate index {digest} not found: {exc.detail}"
        ) from exc
    if served != digest:
        raise VerifyChannelError(
            "candidate-mismatch", f"served index {served} != pointed {digest}"
        )
    manifest = json.loads(body.decode("utf-8"))
    layers = manifest.get("layers") or []
    if not layers:
        raise VerifyChannelError("candidate-invalid", "candidate index has no layers")
    index_bytes = client.download_blob(index_repo, layers[0]["digest"])
    index = json.loads(index_bytes.decode("utf-8"))
    allowed, reason, detail = evaluate_stable_guard(
        index.get("platforms"), repo_root=repo_root())
    if not allowed:
        raise VerifyChannelError(reason, detail)
    return reason


def verify_candidate(args, digest):
    verify = repo_root() / "scripts" / "verify_staging.py"
    proc = subprocess.run(
        [sys.executable, str(verify),
         "--staging-url", args.staging_url, "--prefix", args.prefix,
         "--index-manifest-digest", digest,
         "--token-file", str(args.token_file),
         "--pubkey", str(args.staging_pub), "--pin", str(args.staging_pin),
         "--out-dir", str(args.out_dir)],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        timeout=900, check=False,
    )
    if proc.returncode != 0 or "HDB296-VERIFY-PASS" not in proc.stdout:
        raise VerifyChannelError(
            "candidate-verify-failed",
            f"verify_staging rejected the candidate: {tail(proc.stderr or proc.stdout)}",
        )
    return proc.stdout.strip()


def verify(args, client):
    prefix = args.prefix.rstrip("/")
    repo = channel_repo(prefix)
    tag = args.channel_tag or args.channel
    doc, doc_bytes, bundle_bytes, manifest_digest = download_document(client, repo, tag)
    walk_chain(client, prefix, doc, doc_bytes, bundle_bytes, args.channel_pub, args.channel_pin)
    channels = doc.get("channels") or {}
    entry = channels.get(args.channel)
    if not entry:
        raise VerifyChannelError("channel-empty", f"channel {args.channel} has no pointer")
    version = entry.get("version") or ""
    digest = entry.get("index_manifest_digest") or ""
    if args.channel == "stable" and not FINAL_VERSION.match(version):
        raise VerifyChannelError(
            "stable-version-not-final",
            f"stable version {version!r} is not a final version",
        )
    if args.expected_version and version != args.expected_version:
        raise VerifyChannelError(
            "version-mismatch", f"channel version {version!r} != expected {args.expected_version!r}"
        )
    if args.expected_digest and digest != args.expected_digest:
        raise VerifyChannelError(
            "digest-mismatch", f"channel digest {digest} != expected {args.expected_digest}"
        )
    movement, approval = check_registered_approval(doc, args.channel, entry)
    platform_guard_reason = None
    if args.channel == "stable":
        platform_guard_reason = check_stable_platforms(client, prefix, digest)
    candidate_line = verify_candidate(args, digest)
    rc_entry = channels.get("rc") or {}
    print(
        f"HDB300-VERIFY-PASS channel={args.channel} version={version} "
        f"index_manifest={digest} channel_seq={doc.get('seq')} "
        f"channel_manifest={manifest_digest} "
        f"rc_version={rc_entry.get('version')} rc_digest={rc_entry.get('index_manifest_digest')} "
        f"approval={approval.get('id')} approver={approval.get('approver')} "
        f"movement={movement.get('action')} platform_guard={platform_guard_reason} "
        f"candidate={candidate_line[:400]}"
    )
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--staging-url", required=True)
    parser.add_argument("--prefix", default="hdb296")
    parser.add_argument("--channel", default="stable", choices=["stable", "rc"])
    parser.add_argument("--channel-tag", default=None,
                        help="override the tag to resolve (tamper exercises)")
    parser.add_argument("--token-file", required=True,
                        help="pull-only consumer credential; never the publisher one")
    parser.add_argument("--channel-pub", required=True)
    parser.add_argument("--channel-pin", required=True)
    parser.add_argument("--staging-pub", required=True)
    parser.add_argument("--staging-pin", required=True)
    parser.add_argument("--expected-version", default=None)
    parser.add_argument("--expected-digest", default=None)
    parser.add_argument("--out-dir", required=True)
    args = parser.parse_args(argv)
    try:
        username, password = load_token_file(args.token_file, repo_root())
        if username == "publisher":
            print(
                "HDB300-VERIFY-FAIL reason=publisher-credential "
                "detail=consumer verification must not use the publisher credential",
                file=sys.stderr,
            )
            return 1
        client = RegistryClient(args.staging_url, username, password)
        return verify(args, client)
    except VerifyChannelError as exc:
        print(f"HDB300-VERIFY-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    except RegistryError as exc:
        print(f"HDB300-VERIFY-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    except (KeyError, OSError, ValueError) as exc:
        print(f"HDB300-VERIFY-TOOL-FAIL detail={exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
