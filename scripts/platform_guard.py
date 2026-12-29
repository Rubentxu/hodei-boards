#!/usr/bin/env python3
"""Per-platform declarations and the stable-channel guard (HDB-303).

``packaging/platforms.json`` is the policy document: per platform it
declares the package, the triple/glibc requirements, the support
status (``supported`` / ``experimental`` / ``not-announced``), the
native runner and native test evidence, and the signing requirement.
A platform is only ``supported`` ("announced") with a native runner
and a green native install+MCP+SDK+removal test registered; a cross
build or a QEMU run never counts as native.

This module is the shared consumer of that policy:

- ``scripts/publish_staging.py`` stamps a snapshot of the declared
  platforms a candidate provides into the signed candidate index
  (``index["platforms"]``), so the declaration travels inside the
  signed bytes a consumer verifies.
- ``scripts/promote_channel.py`` refuses to move any pointer into
  ``stable`` for a candidate whose snapshot is not fully supported
  with a registered native test (AC2). ``rc`` is unaffected:
  experimental candidates may circulate there.
- ``scripts/verify_channel.py`` re-checks the same snapshot on the
  consumer side before trusting a ``stable`` pointer.

Retrocompatibility: candidate indexes published before HDB-303 carry
no ``platforms`` snapshot. They are the linux/amd64 baseline and the
guard lets them through (``legacy-no-platform-declaration``); every
index published by the current lane declares its platforms.

Trust boundary (HDB-303 review, F1): the guard enforces the policy
stamped into the signed candidate index; it does not establish that
the stamped declaration is true. The guard refuses ``stable`` for any
platform whose stamped signed policy is not ``supported`` with a
registered native test; the correctness of that stamped declaration
is the signer's responsibility. Whoever holds the publisher signing
root can stamp ``supported`` with a fabricated ``nativeTest`` claim
and without any real proof, and the guard will accept it.
``nativeTest`` is human-reviewable evidence, not a cryptographically
verifiable runner attestation: the guard checks ``result == PASS``,
a non-empty evidence reference and, when the caller supplies a repo
root and the declared evidence is a repo-relative path, that the
evidence file exists in the repo; it does not verify that the
evidence came from a real native run on that platform. Evidence
declared in a form that is not a repo-relative path (absolute path,
URL, free text) is not existence-checked: that limit is declared
here instead of forcing a check that cannot be resolved. Do not
present the guard as a guarantee without this declaration.
"""

import json
from pathlib import Path

PLATFORMS_SCHEMA = "hdb303-platforms/1"
STATUSES = ("supported", "experimental", "not-announced")
REASON_EXPERIMENTAL = "experimental-platform-stable-forbidden"
REASON_NOT_ANNOUNCED = "platform-not-announced-stable-forbidden"
REASON_NATIVE_TEST = "platform-native-test-missing"
REASON_LEGACY = "legacy-no-platform-declaration"


class PlatformError(Exception):
    """A fail-closed rejection carrying a stable machine reason."""

    def __init__(self, reason, detail):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail


def load_platforms(path):
    """Load and minimally validate a platforms policy document."""
    try:
        doc = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise PlatformError(
            "platforms-unreadable", f"cannot read platforms file {path}: {exc}"
        ) from exc
    if doc.get("schema") != PLATFORMS_SCHEMA:
        raise PlatformError(
            "platforms-schema-invalid",
            f"unexpected platforms schema {doc.get('schema')!r}",
        )
    entries = doc.get("platforms")
    if not isinstance(entries, list) or not entries:
        raise PlatformError("platforms-schema-invalid", "platforms list is empty")
    seen_ids, seen_triples = set(), set()
    for entry in entries:
        pid = entry.get("id")
        if not pid or pid in seen_ids:
            raise PlatformError(
                "platforms-schema-invalid", f"duplicate or missing platform id {pid!r}"
            )
        seen_ids.add(pid)
        triple = entry.get("targetTriple")
        if not triple or triple in seen_triples:
            raise PlatformError(
                "platforms-schema-invalid",
                f"{pid}: duplicate or missing targetTriple {triple!r}",
            )
        seen_triples.add(triple)
        if entry.get("status") not in STATUSES:
            raise PlatformError(
                "platforms-schema-invalid",
                f"{pid}: status {entry.get('status')!r} not in {STATUSES}",
            )
        signing = entry.get("signing") or {}
        if not (signing.get("production") or "").strip():
            raise PlatformError(
                "platforms-schema-invalid",
                f"{pid}: signing requirement not declared",
            )
    return doc


def default_platforms_path():
    return Path(__file__).resolve().parent.parent / "packaging" / "platforms.json"


def platform_by_id(doc, platform_id):
    for entry in doc.get("platforms") or []:
        if entry.get("id") == platform_id:
            return entry
    return None


def platform_by_triple(doc, triple):
    for entry in doc.get("platforms") or []:
        if entry.get("targetTriple") == triple:
            return entry
    return None


def derive_platform_ids(doc, receipt):
    """Platform ids a candidate provides, derived from its build receipt."""
    triple = (receipt or {}).get("target") or ""
    entry = platform_by_triple(doc, triple)
    if entry is None:
        raise PlatformError(
            "platform-unknown",
            f"build receipt target {triple!r} is not declared in the "
            "platforms policy; refusing to publish an undeclared platform",
        )
    return [entry["id"]]


def snapshot_for(doc, platform_ids):
    """Signed-index snapshot of the given platforms' declarations."""
    entries = []
    for pid in platform_ids:
        entry = platform_by_id(doc, pid)
        if entry is None:
            raise PlatformError(
                "platform-unknown", f"platform {pid!r} is not declared in the platforms policy"
            )
        native_test = entry.get("nativeTest")
        entries.append({
            "id": entry["id"],
            "os": entry.get("os"),
            "arch": entry.get("arch"),
            "targetTriple": entry.get("targetTriple"),
            "status": entry.get("status"),
            "native_test": (
                {
                    "result": native_test.get("result"),
                    "evidence": native_test.get("evidence"),
                }
                if isinstance(native_test, dict)
                else None
            ),
            "signing_production": (entry.get("signing") or {}).get("production"),
        })
    entries.sort(key=lambda e: e["id"])
    return {"schema": PLATFORMS_SCHEMA, "entries": entries}


def _evidence_file_missing(evidence, repo_root):
    """True only when repo-relative evidence is resolvable but absent.

    Returns False (no objection) when no repo root is supplied or
    when the evidence is not a repo-relative path: absolute paths,
    URLs and free text cannot be resolved against a repo and are
    not existence-checked (declared limit, see module docstring).
    """
    if repo_root is None:
        return False
    text = (evidence or "").strip()
    if not text or "://" in text or any(ch.isspace() for ch in text):
        return False
    rel = Path(text)
    if rel.is_absolute():
        return False
    root = Path(repo_root).resolve()
    try:
        candidate = (root / rel).resolve()
        candidate.relative_to(root)
    except (OSError, ValueError):
        return True
    return not candidate.is_file()


def evaluate_stable_guard(snapshot, repo_root=None):
    """(allowed, reason, detail) for moving a candidate into ``stable``.

    A missing or empty snapshot is a pre-HDB-303 index (linux/amd64
    baseline) and passes. Otherwise every declared platform must be
    ``supported`` with a registered native test (``result == PASS``
    and a non-empty evidence reference; when ``repo_root`` is given
    and the evidence is a repo-relative path, the evidence file must
    also exist in the repo). The guard refuses ``stable`` for any
    platform whose stamped signed policy is not ``supported`` with a
    registered native test (AC2); the correctness of that stamped
    declaration is the signer's responsibility (see the trust
    boundary in the module docstring).
    """
    if not snapshot or not snapshot.get("entries"):
        return True, REASON_LEGACY, "index carries no platform declaration (pre-HDB-303 baseline)"
    entries = snapshot["entries"]
    for entry in entries:
        if entry.get("status") == "experimental":
            return False, REASON_EXPERIMENTAL, (
                f"platform {entry.get('id')} is experimental (cross/no native "
                "test): it may circulate in rc; the guard refuses it in "
                "stable while its stamped signed policy is not supported "
                "with a registered native test"
            )
    for entry in entries:
        if entry.get("status") == "not-announced":
            return False, REASON_NOT_ANNOUNCED, (
                f"platform {entry.get('id')} is not announced (no native "
                "runner/test): refusing to place it in stable"
            )
    for entry in entries:
        if entry.get("status") != "supported":
            return False, REASON_NOT_ANNOUNCED, (
                f"platform {entry.get('id')} has unknown status "
                f"{entry.get('status')!r}; failing closed"
            )
        native_test = entry.get("native_test") or {}
        if native_test.get("result") != "PASS" or not (native_test.get("evidence") or "").strip():
            return False, REASON_NATIVE_TEST, (
                f"platform {entry.get('id')} claims supported without a "
                "registered green native test (result=PASS + evidence)"
            )
        if _evidence_file_missing(native_test.get("evidence"), repo_root):
            return False, REASON_NATIVE_TEST, (
                f"platform {entry.get('id')} claims supported but its "
                f"registered evidence {native_test.get('evidence')!r} does "
                "not exist in the repo; treating it as not supported "
                "(stamped declaration correctness is the signer's "
                "responsibility)"
            )
    declared = ",".join(e["id"] for e in entries)
    return True, "platforms-supported", f"all declared platforms supported with native test: {declared}"
