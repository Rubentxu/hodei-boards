#!/usr/bin/env python3
"""Channel promotion over the HDB-296 staging registry (HDB-300).

Moves a *pointer* between channels of an already published and
tested candidate. Nothing is recompiled or repackaged here: the
candidate index manifest digest in ``rc`` is the exact digest
written to ``stable`` when the promotion succeeds.

The channel state is a versioned document stored in the same
staging registry (repository ``<prefix>/channel``), never a bare
local file:

- one immutable OCI manifest per sequence number under tag
  ``v<seq>`` whose layers are the channel document and its
  cosign bundle, exactly like the HDB-296 candidate index;
- mutable pointer tags ``rc``, ``stable`` and ``current`` always
  resolving to the latest sequence manifest;
- every document carries the full append-only ``history`` and the
  ``approvals`` register, and links to the previous sequence by
  manifest digest and document hash, so a consumer can walk the
  chain and verify every movement signature offline.

A movement (init / set-rc / promote / revoke) is written only
when all of these hold, checked *before* any tag moves:

- a registered approval: an approval JSON file (outside the
  repo) naming approver, approval time and the exact
  action/version/index digest being approved; the approval is
  embedded in the document register and in the movement;
- the movement document is signed with the pinned ephemeral
  exercise cosign key (HDB-291 pattern: empty Sigstore config,
  no network; the private key lives outside the repo and is
  destroyed after the exercise; ``security/signing/`` is never
  touched). A missing key or a signer that does not derive to
  the pinned channel trust root aborts before any write;
- release notes for the movement (text file, embedded with its
  SHA-256); a revoke additionally requires a stated reason;
- the target candidate is *tested*: its index manifest digest
  exists in ``<prefix>/index``, its signed index parses and
  matches the claimed version, and its build receipt plus every
  provenance/signature/SBOM blob are present in the registry.

Promotion rules:

- ``promote`` takes no version or digest of its own: it reads
  the current ``rc`` pointer and writes that same digest to
  ``stable``. The approval must name that digest, so an
  approval can never silently cover a different candidate.
- A prerelease version is never renamed into ``stable``: an
  ``rc`` candidate whose version carries a prerelease (or
  build) suffix aborts with ``reason=prerelease-rename-forbidden``.
  The bytes inside such a package still say "rc", so promoting
  it would relabel them; a final candidate needs new bytes --
  a new version inside the package and therefore a new digest
  -- published and tested as its own candidate first.
- ``revoke`` restores the stable pointer to the previous stable
  value recorded in the history and records its reason; it is
  only allowed directly after a promotion.
- Platform guard (HDB-303, AC2): every movement that writes the
  ``stable`` pointer (``init`` / ``promote`` / ``revoke``) requires
  the candidate index's stamped platform snapshot
  (``scripts/platform_guard.py``) to declare only ``supported``
  platforms with a registered green native test. An experimental
  (cross-built, never natively tested) or not-announced platform
  aborts with ``reason=experimental-platform-stable-forbidden``
  (resp. ``platform-not-announced-stable-forbidden`` /
  ``platform-native-test-missing``) before any tag moves. ``rc``
  is unaffected: experimental candidates may circulate there.
  Indexes published before HDB-303 (no snapshot) are the
  linux/amd64 baseline and pass.

External publication to GitHub Releases or npm is NOT_RUN: no
credentials exist for them (declared since HDB-284). The
controlled channels of this task are the ``rc``/``stable``
pointers over the local staging registry implemented here.

Exit codes: 0 movement written, 1 fail-closed rejection
(``HDB300-FAIL reason=...``), 2 tool/usage error.
"""

import argparse
import hashlib
import json
import os
import re
import sys
from datetime import datetime, timezone
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from platform_guard import evaluate_stable_guard  # noqa: E402
from publish_staging import INDEX_SCHEMA, MANIFEST_MEDIA, manifest_bytes, sign_index_bytes  # noqa: E402
from staging_client import (  # noqa: E402
    EMPTY_CONFIG_BYTES,
    RegistryClient,
    RegistryError,
    digest_of,
    load_token_file,
)

CHANNEL_SCHEMA = "hdb300-channel/1"
CHANNEL_ARTIFACT_TYPE = "application/vnd.hdb300.channel.v1"
FINAL_VERSION = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")
DIGEST_RE = re.compile(r"^sha256:[0-9a-f]{64}$")
SIGNER_DECLARATION = (
    "ephemeral exercise cosign pair generated for the HDB-300 channel "
    "lane (continuation of the HDB-291 exercise pattern): private key "
    "lived outside the repository and was destroyed after signing; "
    "public key pinned only in the exercise evidence directory; the "
    "pinned HDB-291 root in security/signing/ is untouched; a "
    "production channel root (KMS/keyless/operator key) is NOT_RUN"
)


class ChannelError(Exception):
    def __init__(self, reason, detail):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail


def repo_root():
    return Path(__file__).resolve().parent.parent


def is_final_version(version):
    return bool(FINAL_VERSION.match(version or ""))


def load_json_file(path, reason, what):
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ChannelError(reason, f"cannot read {what}: {exc}") from exc


def parse_instant(value, reason, what):
    text = (value or "").strip()
    try:
        parsed = datetime.fromisoformat(text.replace("Z", "+00:00"))
    except ValueError as exc:
        raise ChannelError(
            reason, f"{what} {value!r} is not an ISO-8601 timestamp"
        ) from exc
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def load_approval(path, action, version, index_manifest_digest):
    """Validate the registered approval against the intended movement."""
    approval = load_json_file(path, "approval-unreadable", "approval file")
    approver = (approval.get("approver") or "").strip()
    if not approver:
        raise ChannelError(
            "approval-missing", "approval names no approver; refusing to move a pointer"
        )
    approved_at = parse_instant(
        approval.get("approved_at"), "approval-invalid", "approval approved_at"
    )
    if approval.get("action") != action:
        raise ChannelError(
            "approval-mismatch",
            f"approval action {approval.get('action')!r} != movement {action!r}",
        )
    if approval.get("version") != version:
        raise ChannelError(
            "approval-mismatch",
            f"approval version {approval.get('version')!r} != target {version!r}",
        )
    if approval.get("index_manifest_digest") != index_manifest_digest:
        raise ChannelError(
            "approval-mismatch",
            "approval digest does not match the target index manifest digest",
        )
    return {"approver": approver, "approved_at": approved_at}


def load_release_notes(path):
    try:
        text = Path(path).read_text(encoding="utf-8").strip()
    except OSError as exc:
        raise ChannelError(
            "release-notes-missing", f"cannot read release notes file: {exc}"
        ) from exc
    if not text:
        raise ChannelError("release-notes-missing", "release notes are empty")
    return text


def load_tested_candidate(client, prefix, version, index_manifest_digest):
    """The HDB-296 index behind a digest, or abort as not tested."""
    if not DIGEST_RE.match(index_manifest_digest or ""):
        raise ChannelError(
            "candidate-not-tested", f"{index_manifest_digest!r} is not a sha256 digest"
        )
    index_repo = f"{prefix}/index"
    try:
        manifest_bytes_raw, served, _mt = client.get_manifest(
            index_repo, index_manifest_digest
        )
    except RegistryError as exc:
        raise ChannelError(
            "candidate-not-tested",
            f"index manifest {index_manifest_digest} is not in {index_repo} "
            f"(never published/tested there): {exc.detail}",
        ) from exc
    if served != index_manifest_digest:
        raise ChannelError(
            "candidate-not-tested",
            f"served index manifest {served} != requested {index_manifest_digest}",
        )
    manifest = json.loads(manifest_bytes_raw.decode("utf-8"))
    layers = manifest.get("layers") or []
    if len(layers) < 2:
        raise ChannelError(
            "candidate-not-tested", "candidate index carries no signature bundle layer"
        )
    index_bytes = client.download_blob(index_repo, layers[0]["digest"])
    index = json.loads(index_bytes.decode("utf-8"))
    if index.get("schema") != INDEX_SCHEMA:
        raise ChannelError(
            "candidate-not-tested", f"unexpected candidate index schema {index.get('schema')!r}"
        )
    if index.get("version") != version:
        raise ChannelError(
            "candidate-not-tested",
            f"candidate index version {index.get('version')!r} != claimed {version!r}",
        )
    receipt = index.get("build_receipt") or {}
    if not receipt.get("digest") or not client.blob_exists(
        receipt.get("repo", ""), receipt["digest"]
    ):
        raise ChannelError(
            "candidate-not-tested", "candidate has no build receipt in the registry"
        )
    for entry in index.get("artifacts") or []:
        if not client.blob_exists(entry.get("repo", ""), (entry.get("blob") or {}).get("digest", "")):
            raise ChannelError(
                "candidate-not-tested", f"{entry.get('kind')} blob missing from registry"
            )
        for field in ("provenance", "signature", "sbom", "artifact_signature"):
            ref = entry.get(field)
            if ref and not client.blob_exists(ref.get("repo", ""), ref.get("digest", "")):
                raise ChannelError(
                    "candidate-not-tested",
                    f"{entry.get('kind')} {field} blob missing from registry",
                )
        try:
            client.get_manifest(entry["repo"], entry["manifest_digest"])
        except RegistryError as exc:
            raise ChannelError(
                "candidate-not-tested",
                f"{entry.get('kind')} manifest {entry['manifest_digest']} missing: {exc.detail}",
            ) from exc
    return index


def check_stable_platform_guard(index):
    """Refuse any stable-bound candidate that is not fully supported.

    Evaluates the platform snapshot stamped into the signed index at
    publish time (HDB-303). Legacy indexes without a snapshot are
    the linux/amd64 baseline and pass (see platform_guard). The repo
    root is supplied so declared repo-relative native-test evidence
    must exist in this checkout before ``supported`` is accepted.
    """
    repo_root = Path(__file__).resolve().parent.parent
    allowed, reason, detail = evaluate_stable_guard(
        index.get("platforms"), repo_root=repo_root)
    if not allowed:
        raise ChannelError(reason, detail)
    return reason


def channel_repo(prefix):
    return f"{prefix}/channel"


def load_current_channel(client, prefix):
    """(document, document_bytes, manifest_digest) behind ``current`` or None."""
    repo = channel_repo(prefix)
    if client.head_manifest_digest(repo, "current") is None:
        return None
    body, manifest_digest, _mt = client.get_manifest(repo, "current")
    manifest = json.loads(body.decode("utf-8"))
    layers = manifest.get("layers") or []
    if len(layers) < 2:
        raise ChannelError("channel-invalid", "channel manifest has no signature layer")
    doc_bytes = client.download_blob(repo, layers[0]["digest"])
    doc = json.loads(doc_bytes.decode("utf-8"))
    if doc.get("schema") != CHANNEL_SCHEMA:
        raise ChannelError("channel-invalid", f"unexpected channel schema {doc.get('schema')!r}")
    return doc, doc_bytes, manifest_digest


def previous_stable(doc):
    """Last stable value before the current one, from promote/init movements."""
    current_digest = (doc.get("channels") or {}).get("stable", {}).get("index_manifest_digest") \
        if (doc.get("channels") or {}).get("stable") else None
    for movement in reversed(doc.get("history") or []):
        if movement.get("action") in ("init", "promote"):
            target = movement.get("to_stable") or {}
            if target.get("index_manifest_digest") != current_digest:
                return target or None
    return None


def write_movement(args, client, prefix, action, channels, version, digest, reason=None):
    """Sign and store one channel sequence; every guard runs before this."""
    pin = load_json_file(args.channel_pin, "pin-unreadable", "channel trust pin")
    pubkey_sha = hashlib.sha256(Path(args.channel_pub).read_bytes()).hexdigest()
    if pubkey_sha != pin.get("public_key_sha256"):
        raise ChannelError("pin-invalid", "channel public key does not hash to the pinned fingerprint")

    current = load_current_channel(client, prefix)
    if action == "init":
        if current is not None:
            raise ChannelError("channel-exists", "channel already initialized; refusing a second init")
        prev_doc, prev_seq, prev_link = None, 0, None
        from_rc = from_stable = None
        approvals, history = [], []
    else:
        if current is None:
            raise ChannelError("channel-missing", "channel not initialized; run init first")
        prev_doc, _prev_bytes, prev_manifest_digest = current
        prev_seq = int(prev_doc.get("seq") or 0)
        prev_link = {
            "manifest_digest": prev_manifest_digest,
            "document_sha256": hashlib.sha256(current[1]).hexdigest(),
        }
        from_rc = (prev_doc.get("channels") or {}).get("rc")
        from_stable = (prev_doc.get("channels") or {}).get("stable")
        approvals = list(prev_doc.get("approvals") or [])
        history = list(prev_doc.get("history") or [])

    approval = load_approval(args.approval_file, action, version, digest)
    notes = load_release_notes(args.release_notes_file)
    notes_sha = hashlib.sha256(notes.encode("utf-8")).hexdigest()
    at = parse_instant(args.at, "movement-invalid", "movement time") if args.at else \
        datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    seq = prev_seq + 1
    approval_id = f"apr-{seq:04d}"
    approvals.append({
        "id": approval_id,
        "action": action,
        "approver": approval["approver"],
        "approved_at": approval["approved_at"],
        "version": version,
        "index_manifest_digest": digest,
        "release_notes_sha256": notes_sha,
    })
    history.append({
        "seq": seq,
        "action": action,
        "at": at,
        "version": version,
        "index_manifest_digest": digest,
        "from_rc": from_rc,
        "to_rc": channels.get("rc"),
        "from_stable": from_stable,
        "to_stable": channels.get("stable"),
        "approval_id": approval_id,
        "approver": approval["approver"],
        "approved_at": approval["approved_at"],
        "release_notes": notes,
        "release_notes_sha256": notes_sha,
        "reason": reason,
    })
    doc = {
        "schema": CHANNEL_SCHEMA,
        "task": "HDB-300",
        "prefix": prefix,
        "seq": seq,
        "created_at": at,
        "channels": channels,
        "approvals": approvals,
        "history": history,
        "previous_channel": prev_link,
        "trust": {
            "issuer": pin.get("issuer"),
            "public_key_sha256": pubkey_sha,
        },
        "signer": SIGNER_DECLARATION,
        "external_publication": {
            "github_releases": "NOT_RUN",
            "npm": "NOT_RUN",
            "reason": "no external credentials exist (declared since HDB-284); "
                      "controlled channels are the rc/stable pointers over staging",
        },
    }
    doc_bytes = (json.dumps(doc, indent=2, sort_keys=True) + "\n").encode()
    try:
        bundle_bytes = sign_index_bytes(
            args.cosign_key, args.channel_pub, args.channel_pin, doc_bytes
        )
    except Exception as exc:  # PublishError from the shared signer
        raise ChannelError(getattr(exc, "reason", "signing-failed"), str(exc)) from exc

    repo = channel_repo(prefix)
    client.upload_blob(repo, EMPTY_CONFIG_BYTES)
    doc_digest = client.upload_blob(repo, doc_bytes)
    bundle_digest = client.upload_blob(repo, bundle_bytes)
    body = manifest_bytes(
        CHANNEL_ARTIFACT_TYPE,
        "application/json", doc_digest, len(doc_bytes),
        extra_layers=[{
            "mediaType": "application/json",
            "digest": bundle_digest,
            "size": len(bundle_bytes),
        }],
    )
    body_digest = digest_of(body)
    existing = client.head_manifest_digest(repo, f"v{seq}")
    if existing is not None and existing != body_digest:
        raise ChannelError(
            "channel-seq-conflict",
            f"tag v{seq} already points to {existing}; refusing to rewrite history",
        )
    if existing is None:
        client.put_manifest(repo, f"v{seq}", body, MANIFEST_MEDIA)
    for tag in ("current", "rc", "stable"):
        client.put_manifest(repo, tag, body, MANIFEST_MEDIA)
    stable = channels.get("stable") or {}
    rc = channels.get("rc") or {}
    print(
        f"HDB300-PASS action={action} seq={seq} channel_manifest={body_digest} "
        f"stable={stable.get('version')} stable_digest={stable.get('index_manifest_digest')} "
        f"rc={rc.get('version')} rc_digest={rc.get('index_manifest_digest')} "
        f"approval={approval_id} approver={approval['approver']}"
    )
    return 0


def make_client(args):
    username, password = load_token_file(args.token_file, repo_root())
    return RegistryClient(args.staging_url, username, password)


def pointer(version, digest):
    return {"version": version, "index_manifest_digest": digest}


def action_init(args):
    client = make_client(args)
    prefix = args.prefix.rstrip("/")
    if not is_final_version(args.version):
        raise ChannelError(
            "stable-version-not-final",
            f"initial stable version {args.version!r} is not a final version",
        )
    index = load_tested_candidate(client, prefix, args.version, args.index_manifest_digest)
    check_stable_platform_guard(index)
    channels = {"rc": None, "stable": pointer(args.version, args.index_manifest_digest)}
    return write_movement(
        args, client, prefix, "init", channels, args.version, args.index_manifest_digest
    )


def action_set_rc(args):
    client = make_client(args)
    prefix = args.prefix.rstrip("/")
    load_tested_candidate(client, prefix, args.version, args.index_manifest_digest)
    current = load_current_channel(client, prefix)
    if current is None:
        raise ChannelError("channel-missing", "channel not initialized; run init first")
    doc = current[0]
    channels = {
        "rc": pointer(args.version, args.index_manifest_digest),
        "stable": (doc.get("channels") or {}).get("stable"),
    }
    return write_movement(
        args, client, prefix, "set-rc", channels, args.version, args.index_manifest_digest
    )


def action_promote(args):
    client = make_client(args)
    prefix = args.prefix.rstrip("/")
    current = load_current_channel(client, prefix)
    if current is None:
        raise ChannelError("channel-missing", "channel not initialized; run init first")
    doc = current[0]
    channels = doc.get("channels") or {}
    rc = channels.get("rc")
    if not rc:
        raise ChannelError("rc-empty", "rc channel has no candidate to promote")
    version = rc.get("version") or ""
    digest = rc.get("index_manifest_digest") or ""
    if not is_final_version(version):
        raise ChannelError(
            "prerelease-rename-forbidden",
            f"rc candidate version {version!r} carries a prerelease/build "
            "suffix; renaming it inside the same package would relabel "
            "bytes that still say prerelease. Publish and test a final "
            "candidate (new bytes, new digest) first",
        )
    stable = channels.get("stable")
    if stable and stable.get("index_manifest_digest") == digest:
        raise ChannelError("already-promoted", f"{version} is already the stable pointer")
    # Re-validate the exact bytes being promoted are still the tested ones.
    index = load_tested_candidate(client, prefix, version, digest)
    check_stable_platform_guard(index)
    new_channels = {"rc": rc, "stable": pointer(version, digest)}
    return write_movement(args, client, prefix, "promote", new_channels, version, digest)


def action_revoke(args):
    client = make_client(args)
    prefix = args.prefix.rstrip("/")
    reason = (args.reason or "").strip()
    if not reason:
        raise ChannelError("revoke-reason-missing", "revocation requires a stated reason")
    current = load_current_channel(client, prefix)
    if current is None:
        raise ChannelError("channel-missing", "channel not initialized; run init first")
    doc = current[0]
    stable_moves = [
        m for m in (doc.get("history") or []) if m.get("action") in ("init", "promote", "revoke")
    ]
    if not stable_moves or stable_moves[-1].get("action") != "promote":
        raise ChannelError("nothing-to-revoke", "last stable movement was not a promotion")
    target = previous_stable(doc)
    if not target:
        raise ChannelError("nothing-to-revoke", "no previous stable pointer in history")
    version = target.get("version") or ""
    digest = target.get("index_manifest_digest") or ""
    index = load_tested_candidate(client, prefix, version, digest)
    check_stable_platform_guard(index)
    channels = {"rc": (doc.get("channels") or {}).get("rc"), "stable": target}
    return write_movement(
        args, client, prefix, "revoke", channels, version, digest, reason=reason
    )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="mode", required=True)

    def common(p):
        p.add_argument("--staging-url", required=True)
        p.add_argument("--prefix", default="hdb296")
        p.add_argument("--token-file", required=True)
        p.add_argument("--channel-pub", required=True)
        p.add_argument("--channel-pin", required=True)
        p.add_argument("--cosign-key", required=True)
        p.add_argument("--approval-file", required=True)
        p.add_argument("--release-notes-file", required=True)
        p.add_argument("--at", default=None, help="movement timestamp (ISO-8601); default now")

    p_init = sub.add_parser("init")
    common(p_init)
    p_init.add_argument("--version", required=True)
    p_init.add_argument("--index-manifest-digest", required=True)

    p_rc = sub.add_parser("set-rc")
    common(p_rc)
    p_rc.add_argument("--version", required=True)
    p_rc.add_argument("--index-manifest-digest", required=True)

    common(sub.add_parser("promote"))

    p_revoke = sub.add_parser("revoke")
    common(p_revoke)
    p_revoke.add_argument("--reason", required=True)

    args = parser.parse_args(argv)
    handler = {
        "init": action_init,
        "set-rc": action_set_rc,
        "promote": action_promote,
        "revoke": action_revoke,
    }[args.mode]
    try:
        return handler(args)
    except ChannelError as exc:
        print(f"HDB300-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    except RegistryError as exc:
        print(f"HDB300-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    except (KeyError, OSError, ValueError) as exc:
        print(f"HDB300-TOOL-FAIL detail={exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
