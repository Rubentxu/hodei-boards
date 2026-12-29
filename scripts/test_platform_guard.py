#!/usr/bin/env python3
"""Unit tests for the HDB-303 platform policy and stable guard.

Covers ``packaging/platforms.json`` (schema, per-platform status,
triple uniqueness, signing declared for every platform, expansion
priority) and ``scripts/platform_guard.evaluate_stable_guard``:
experimental and not-announced platforms are refused in stable,
supported platforms require a registered green native test, and
legacy (pre-HDB-303) indexes without a snapshot still pass.

The end-to-end promote/verify behaviour over a real registry is
covered by the HDB-303 section of ``scripts/test_promote_channel.py``.

Run with: python3 scripts/test_platform_guard.py
Exit 0 PASS, 1 FAIL.
"""

import copy
import json
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from platform_guard import (  # noqa: E402
    PlatformError,
    STATUSES,
    default_platforms_path,
    derive_platform_ids,
    evaluate_stable_guard,
    load_platforms,
    platform_by_id,
    snapshot_for,
)

REPO = Path(__file__).resolve().parent.parent


class Failure(Exception):
    pass


def check(label, condition, detail=""):
    status = "PASS" if condition else "FAIL"
    print(f"{status} {label} {detail}".strip())
    if not condition:
        raise Failure(label)


def entry(doc, pid):
    found = platform_by_id(doc, pid)
    check(f"platform-{pid}-declared", found is not None)
    return found


def main():
    try:
        doc = load_platforms(default_platforms_path())
        check("policy-loads", doc.get("schema") == "hdb303-platforms/1")
        ids = [p["id"] for p in doc["platforms"]]
        check("policy-platforms", ids == [
            "linux/amd64", "linux/arm64", "macos/arm64", "windows/amd64"], str(ids))
        check("expansion-priority-arm64-first",
              (doc.get("expansionPriority") or [None])[0] == "linux/arm64",
              str(doc.get("expansionPriority")))
        for pid in ids:
            e = entry(doc, pid)
            check(f"{pid}-status-valid", e["status"] in STATUSES, e["status"])
            check(f"{pid}-signing-declared",
                  bool((e.get("signing") or {}).get("production", "").strip()),
                  (e.get("signing") or {}).get("production", "")[:60])
            check(f"{pid}-triple-declared", bool(e.get("targetTriple")))

        amd64 = entry(doc, "linux/amd64")
        check("amd64-supported", amd64["status"] == "supported")
        native = amd64.get("nativeTest") or {}
        check("amd64-native-test-registered",
              native.get("result") == "PASS" and bool(native.get("evidence")))
        check("amd64-native-evidence-exists",
              (REPO / native["evidence"]).is_file(), native.get("evidence", ""))

        arm64 = entry(doc, "linux/arm64")
        check("arm64-experimental", arm64["status"] == "experimental")
        check("arm64-no-native-test", arm64.get("nativeTest") is None)
        for pid in ("macos/arm64", "windows/amd64"):
            e = entry(doc, pid)
            check(f"{pid}-not-announced", e["status"] == "not-announced")
            check(f"{pid}-no-native-test", e.get("nativeTest") is None)

        # --- Guard evaluation over stamped snapshots ---------------------
        allowed, reason, _ = evaluate_stable_guard(
            snapshot_for(doc, ["linux/amd64"]), repo_root=REPO)
        check("guard-amd64-supported-passes", allowed, reason)

        allowed, reason, detail = evaluate_stable_guard(
            snapshot_for(doc, ["linux/arm64"]), repo_root=REPO)
        check("guard-arm64-experimental-refused", not allowed
              and reason == "experimental-platform-stable-forbidden",
              f"{reason} {detail[:80]}")

        allowed, reason, _ = evaluate_stable_guard(
            snapshot_for(doc, ["linux/amd64", "linux/arm64"]), repo_root=REPO)
        check("guard-mixed-experimental-refused", not allowed
              and reason == "experimental-platform-stable-forbidden", reason)

        for pid in ("macos/arm64", "windows/amd64"):
            allowed, reason, _ = evaluate_stable_guard(
                snapshot_for(doc, [pid]), repo_root=REPO)
            check(f"guard-{pid}-refused", not allowed
                  and reason == "platform-not-announced-stable-forbidden", reason)

        # Supported in name only (no registered native test) still refuses.
        flipped = copy.deepcopy(doc)
        arm = platform_by_id(flipped, "linux/arm64")
        arm["status"] = "supported"
        allowed, reason, _ = evaluate_stable_guard(
            snapshot_for(flipped, ["linux/arm64"]), repo_root=REPO)
        check("guard-supported-without-native-test-refused", not allowed
              and reason == "platform-native-test-missing", reason)

        # Supported WITH a registered native test passes (simulated runner;
        # the evidence file exists in the repo).
        arm["nativeTest"] = {
            "result": "PASS",
            "evidence": "compat/evidence/hdb-303/receipt.json",
        }
        allowed, reason, _ = evaluate_stable_guard(
            snapshot_for(flipped, ["linux/arm64"]), repo_root=REPO)
        check("guard-arm64-supported-with-native-test-passes", allowed, reason)

        # Supported whose declared repo-relative evidence file is absent
        # from the repo is treated as not supported (HDB-303 F3).
        arm["nativeTest"] = {
            "result": "PASS",
            "evidence": "compat/evidence/hdb-303/does-not-exist.json",
        }
        allowed, reason, _ = evaluate_stable_guard(
            snapshot_for(flipped, ["linux/arm64"]), repo_root=REPO)
        check("guard-supported-missing-evidence-file-refused", not allowed
              and reason == "platform-native-test-missing", reason)

        # Documented limit: evidence that is not a resolvable repo path
        # (free text here) is not existence-checked, only required
        # non-empty; see the trust boundary in platform_guard.
        arm["nativeTest"] = {
            "result": "PASS",
            "evidence": "external runner note (not a repo path)",
        }
        allowed, reason, _ = evaluate_stable_guard(
            snapshot_for(flipped, ["linux/arm64"]), repo_root=REPO)
        check("guard-nonrepo-evidence-not-existence-checked", allowed, reason)

        # Legacy indexes (pre-HDB-303, no snapshot) keep passing.
        for legacy in (None, {}, {"schema": "hdb303-platforms/1", "entries": []}):
            allowed, reason, _ = evaluate_stable_guard(legacy)
            check("guard-legacy-passes", allowed, reason)

        # --- Derivation from build receipts ------------------------------
        derived = derive_platform_ids(doc, {"target": "x86_64-unknown-linux-gnu"})
        check("derive-amd64-from-receipt", derived == ["linux/amd64"], str(derived))
        try:
            derive_platform_ids(doc, {"target": "sparc64-unknown-linux-gnu"})
            check("derive-unknown-triple-refused", False)
        except PlatformError as exc:
            check("derive-unknown-triple-refused",
                  exc.reason == "platform-unknown", exc.detail[:80])

        # --- Policy validation rejects a bogus status ---------------------
        bogus = copy.deepcopy(doc)
        bogus["platforms"][0]["status"] = "announced-ish"
        with tempfile.TemporaryDirectory(prefix="hdb303-test-") as tmp:
            bad = Path(tmp) / "platforms.json"
            bad.write_text(json.dumps(bogus))
            try:
                load_platforms(bad)
                check("policy-bogus-status-refused", False)
            except PlatformError as exc:
                check("policy-bogus-status-refused",
                      exc.reason == "platforms-schema-invalid", exc.detail[:80])

        print("HDB303-GUARD-PASS policy + stable guard unit checks")
        return 0
    except Failure:
        return 1


if __name__ == "__main__":
    sys.exit(main())
