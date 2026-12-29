#!/usr/bin/env python3
"""Validate deploy/install-manifest.json against the real batch surfaces.

HDB-275 (KUBE-01): the manifest declares, per profile (local, private,
team), the channel, the version, the destination, the required and
optional capabilities, the network requirement and the batch
artifacts. This validator is the consumer of every declared field:

- It crosses the source revision (SHA) between `--version`, the local
  API (`GET /api/capabilities`), the `discover` document (which carries
  the same build revision since HDB-275) and the repository HEAD. A
  discovery document without a revision, or with a mismatched one,
  fails the crossing.
- It recomputes the SHA-256 digest of every declared artifact
  descriptor (file content, or for a directory the SHA-256 over the
  sorted `<content-sha256>  <relative-path>` lines).
- Stable gate (AC2): a profile labelled `stable` is rejected when a
  required capability is absent or false in the served capabilities,
  or when the revision is unknown, dirty or mismatched.

Artifact digests cover the in-repository descriptors of the batch
(install script, completions, chart, OCI recipe). Built artifacts
(signed tarball, OCI image digest) are not produced yet; that limit
is declared in deploy/install-manifest.md, not hidden here.

Usage:
    python3 deploy/validate_install_manifest.py \
        --binary target/release/hodei-boards \
        --capabilities-url http://127.0.0.1:6420/api/capabilities \
        --discover-url http://127.0.0.1:6420/api/capabilities/discover

Exit 0 means every check passed; exit 1 means validation failed;
exit 2 means the validator itself could not run (missing input).
"""

import argparse
import hashlib
import json
import re
import subprocess
import sys
import urllib.request
from pathlib import Path

SUPPORTED_MANIFEST_VERSION = 2
SUPPORTED_DISCOVERY_VERSIONS = {1}
CAPABILITY_VOCAB = {
    "browserApi",
    "embeddedClient",
    "mcpStdio",
    "hostedHttpServer",
    "hostedPostgresServer",
    "operator",
}
REQUIRES_VOCAB = {"artifacts", "factory", "graph"}
PROFILE_IDS = {"local", "private", "team"}
CHANNELS = {"dev", "candidate", "stable"}
EXPECTED_DESTINATION = {
    "local": "local-prefix",
    "private": "kubernetes-private",
    "team": "kubernetes-team",
}
EXPECTED_NETWORK = {
    "local": "none",
    "private": "cluster-internal",
    "team": "public-tls",
}
ARTIFACT_KINDS = {"binary", "completions", "helm-chart", "oci-image"}
EXPECTED_ARTIFACT_KINDS = {
    "local": {"binary", "completions"},
    "private": {"helm-chart", "oci-image"},
    "team": {"helm-chart", "oci-image"},
}
VERSION_RE = re.compile(r"^\d+\.\d+\.\d+$")
VERSION_LINE_RE = re.compile(
    r"^hodei-boards (\S+) \(revision (\S+), profile (\S+)\)\s*$"
)
SHORT_SHA_LEN = 12


def compute_digest(path: Path) -> str:
    """SHA-256 of a file, or of the sorted per-file digests of a tree."""
    if path.is_dir():
        digest = hashlib.sha256()
        for member in sorted(path.rglob("*")):
            if member.is_file():
                rel = member.relative_to(path).as_posix()
                digest.update(f"{_file_sha256(member)}  {rel}\n".encode())
        return digest.hexdigest()
    return _file_sha256(path)


def _file_sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def short_revision(revision: str) -> str:
    base = revision[:-6] if revision.endswith("-dirty") else revision
    return base[:SHORT_SHA_LEN].lower()


def git_head(repo_root: Path):
    try:
        out = subprocess.run(
            ["git", "-C", str(repo_root), "rev-parse", "HEAD"],
            capture_output=True, text=True, timeout=10, check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if out.returncode != 0:
        return None
    head = out.stdout.strip()
    return head if head else None


def run_version_line(binary: Path):
    out = subprocess.run(
        [str(binary), "--version"],
        capture_output=True, text=True, timeout=30, check=False,
    )
    if out.returncode != 0:
        return None
    match = VERSION_LINE_RE.match(out.stdout.strip().splitlines()[0])
    if not match:
        return None
    return {
        "version": match.group(1),
        "revision": match.group(2),
        "profile": match.group(3),
    }


def run_discover(binary: Path):
    out = subprocess.run(
        [str(binary), "capabilities", "discover", "--json"],
        capture_output=True, text=True, timeout=30, check=False,
    )
    if out.returncode != 0:
        return None
    try:
        return json.loads(out.stdout)
    except json.JSONDecodeError:
        return None


def fetch_json(url: str):
    with urllib.request.urlopen(url, timeout=10) as response:  # noqa: S310
        return json.loads(response.read().decode("utf-8"))


def load_json_file(path: Path):
    return json.loads(path.read_text(encoding="utf-8"))


def workspace_version(repo_root: Path):
    text = (repo_root / "Cargo.toml").read_text(encoding="utf-8")
    section = re.search(r"\[workspace\.package\](.*?)(?:\n\[|\Z)", text, re.S)
    if not section:
        return None
    match = re.search(r'^version\s*=\s*"([^"]+)"', section.group(1), re.M)
    return match.group(1) if match else None


def chart_app_version(repo_root: Path):
    chart = repo_root / "deploy" / "helm" / "hodei-boards" / "Chart.yaml"
    match = re.search(r'^appVersion:\s*"?([^"\n]+)"?', chart.read_text(encoding="utf-8"), re.M)
    return match.group(1).strip() if match else None


def validate(manifest_path, repo_root, binary=None, capabilities=None,
             discover_doc=None, expect_revision=None):
    """Cross-check the manifest; return a report dict (never raises IO)."""
    errors = []
    report = {
        "manifest": str(manifest_path),
        "verdict": "PASS",
        "errors": errors,
        "revision": {"expectedHead": None, "binary": None, "api": None,
                     "discover": None, "known": False, "dirty": False},
        "capabilitiesSource": "declared-baseline",
        "discover": None,
        "profiles": [],
    }
    manifest_path = Path(manifest_path)
    repo_root = Path(repo_root)
    try:
        manifest = load_json_file(manifest_path)
    except (OSError, json.JSONDecodeError) as error:
        errors.append(f"manifest unreadable: {error}")
        report["verdict"] = "FAIL"
        return report

    version = manifest.get("version")
    if manifest.get("manifestVersion") != SUPPORTED_MANIFEST_VERSION:
        errors.append(f"manifestVersion must be {SUPPORTED_MANIFEST_VERSION}")
    if manifest.get("product") != "hodei-boards":
        errors.append("product must be hodei-boards")
    if not isinstance(version, str) or not VERSION_RE.match(version):
        errors.append(f"version must be X.Y.Z, got {version!r}")
    if manifest.get("discoverySchemaVersion") not in SUPPORTED_DISCOVERY_VERSIONS:
        errors.append("discoverySchemaVersion unsupported: "
                      f"{manifest.get('discoverySchemaVersion')!r}")
    # Backward-compatible baseline consumed by the HDB-36 receipt runner.
    if manifest.get("profile") != "partial":
        errors.append('baseline profile must stay "partial"')
    if manifest.get("fullParityClaimed") is not False:
        errors.append("fullParityClaimed must be false")
    baseline_caps = manifest.get("capabilities") or {}
    if set(baseline_caps) != CAPABILITY_VOCAB:
        errors.append(f"baseline capabilities must be {sorted(CAPABILITY_VOCAB)}")
    if set(manifest.get("requires") or {}) != REQUIRES_VOCAB:
        errors.append(f"requires must be {sorted(REQUIRES_VOCAB)}")

    # Package version coherence: Cargo workspace and chart appVersion.
    try:
        cargo_version = workspace_version(repo_root)
    except OSError:
        cargo_version = None
    if cargo_version != version:
        errors.append(f"Cargo workspace version {cargo_version!r} != manifest {version!r}")
    try:
        app_version = chart_app_version(repo_root)
    except OSError:
        app_version = None
    if app_version != version:
        errors.append(f"chart appVersion {app_version!r} != manifest {version!r}")

    # Served capabilities: external document wins over the declared baseline.
    served_caps = baseline_caps
    served_requires = manifest.get("requires")
    if capabilities is not None:
        report["capabilitiesSource"] = "external"
        served_caps = capabilities.get("capabilities") or {}
        served_requires = capabilities.get("requires", served_requires)
        if set(served_caps) != CAPABILITY_VOCAB:
            errors.append("served capabilities keys differ from the vocabulary")
        for key in CAPABILITY_VOCAB & set(served_caps):
            if served_caps[key] != baseline_caps.get(key):
                errors.append(f"capability {key}: served {served_caps[key]!r} "
                              f"!= manifest baseline {baseline_caps.get(key)!r}")
        if served_requires != manifest.get("requires"):
            errors.append("served requires differ from manifest requires")
        api_revision = capabilities.get("revision")
        report["revision"]["api"] = api_revision
        if not isinstance(api_revision, str) or not api_revision:
            errors.append("capabilities document carries no revision; "
                          "SHA crossing impossible")
        if capabilities.get("servingProfile") != "local":
            errors.append("served servingProfile must be local")

    # Revision crossing: binary --version against git HEAD / expectation.
    expected = expect_revision or git_head(repo_root)
    report["revision"]["expectedHead"] = expected
    binary_info = None
    if binary is not None:
        binary_info = run_version_line(Path(binary))
        if binary_info is None:
            errors.append("binary --version output not understood")
        else:
            revision = binary_info["revision"]
            report["revision"]["binary"] = revision
            report["revision"]["known"] = revision != "unknown"
            report["revision"]["dirty"] = revision.endswith("-dirty")
            if binary_info["version"] != version:
                errors.append(f"binary version {binary_info['version']!r} "
                              f"!= manifest {version!r}")
            if expected and report["revision"]["known"]:
                if short_revision(revision) != expected[:SHORT_SHA_LEN].lower():
                    errors.append(f"binary revision {revision!r} does not match "
                                  f"expected HEAD {expected[:SHORT_SHA_LEN]!r}")
    api_revision = report["revision"]["api"]
    if api_revision is not None and binary_info is not None:
        if api_revision != binary_info["revision"]:
            errors.append(f"API revision {api_revision!r} != binary revision "
                          f"{binary_info['revision']!r}")
    if (api_revision is not None and expected
            and short_revision(api_revision) != expected[:SHORT_SHA_LEN].lower()):
        errors.append(f"API revision {api_revision!r} does not match expected HEAD")

    # Discovery document: crossed by revision SHA, profile and schema
    # version. Since HDB-275 the document carries the build revision;
    # a document without one cannot be crossed and fails here.
    if discover_doc is None and binary is not None:
        discover_doc = run_discover(Path(binary))
    if discover_doc is None and binary is not None:
        # A supplied binary makes the discover crossing mandatory: an
        # unobtainable or invalid document fails, never silently skips.
        errors.append("discover document could not be obtained from the "
                      "supplied binary; SHA crossing impossible")
    elif discover_doc is not None:
        doc_revision = discover_doc.get("revision")
        report["revision"]["discover"] = doc_revision
        report["discover"] = {
            "schemaVersion": discover_doc.get("schemaVersion"),
            "profile": discover_doc.get("profile"),
            "count": discover_doc.get("count"),
            "revision": doc_revision,
            "revisionCarriedByDocument": bool(doc_revision),
        }
        if not isinstance(doc_revision, str) or not doc_revision:
            errors.append("discover document carries no revision; "
                          "SHA crossing impossible")
        else:
            if expected and short_revision(doc_revision) != expected[:SHORT_SHA_LEN].lower():
                errors.append(f"discover revision {doc_revision!r} does not match "
                              f"expected HEAD {expected[:SHORT_SHA_LEN]!r}")
            if binary_info is not None and doc_revision != binary_info["revision"]:
                errors.append(f"discover revision {doc_revision!r} != binary revision "
                              f"{binary_info['revision']!r}")
            if api_revision is not None and doc_revision != api_revision:
                errors.append(f"discover revision {doc_revision!r} != API revision "
                              f"{api_revision!r}")
        if discover_doc.get("schemaVersion") != manifest.get("discoverySchemaVersion"):
            errors.append("discover schemaVersion differs from manifest "
                          "discoverySchemaVersion")
        if discover_doc.get("profile") != "local":
            errors.append("discover profile must be local")
        if discover_doc.get("versionStatus") != "supported":
            errors.append("discover versionStatus must be supported")
        listed = discover_doc.get("capabilities") or []
        if discover_doc.get("count") != len(listed) or not listed:
            errors.append("discover count must equal its non-empty listing")

    # Per-profile schema, artifact digests and the stable gate.
    profiles = manifest.get("profiles") or []
    ids = [p.get("id") for p in profiles]
    if set(ids) != PROFILE_IDS or len(ids) != len(PROFILE_IDS):
        errors.append(f"profiles must be exactly {sorted(PROFILE_IDS)}, got {ids}")
    for profile in profiles:
        pid = profile.get("id")
        entry = {"id": pid, "channel": profile.get("channel"), "stableBlocked": []}
        report["profiles"].append(entry)
        if profile.get("channel") not in CHANNELS:
            errors.append(f"{pid}: channel must be one of {sorted(CHANNELS)}")
        if profile.get("version") != version:
            errors.append(f"{pid}: profile version differs from manifest version")
        destination = profile.get("destination") or {}
        if destination.get("kind") != EXPECTED_DESTINATION.get(pid):
            errors.append(f"{pid}: destination.kind must be "
                          f"{EXPECTED_DESTINATION.get(pid)!r}")
        installer = destination.get("installer") or ""
        if not installer or not (repo_root / installer).exists():
            errors.append(f"{pid}: destination.installer missing on disk: {installer!r}")
        if profile.get("networkRequirement") != EXPECTED_NETWORK.get(pid):
            errors.append(f"{pid}: networkRequirement must be "
                          f"{EXPECTED_NETWORK.get(pid)!r}")
        required = profile.get("requiredCapabilities") or []
        optional = profile.get("optionalCapabilities") or []
        if not required:
            errors.append(f"{pid}: requiredCapabilities must be non-empty")
        if set(required) & set(optional):
            errors.append(f"{pid}: required and optional capabilities overlap")
        unknown_caps = (set(required) | set(optional)) - CAPABILITY_VOCAB
        if unknown_caps:
            errors.append(f"{pid}: unknown capabilities {sorted(unknown_caps)}")
        artifacts = profile.get("artifacts") or []
        if not artifacts:
            errors.append(f"{pid}: at least one artifact is required")
        for artifact in artifacts:
            kind = artifact.get("kind")
            descriptor = artifact.get("descriptor") or ""
            target = repo_root / descriptor
            if kind not in ARTIFACT_KINDS:
                errors.append(f"{pid}/{kind}: unknown artifact kind")
            elif kind not in EXPECTED_ARTIFACT_KINDS.get(pid, set()):
                errors.append(f"{pid}/{kind}: artifact kind not allowed for "
                              f"this profile destination")
            if not descriptor or not target.exists():
                errors.append(f"{pid}/{kind}: descriptor missing on disk: {descriptor!r}")
            elif artifact.get("sha256") != compute_digest(target):
                errors.append(f"{pid}/{kind}: sha256 mismatch for {descriptor}")
        if profile.get("channel") == "stable":
            blocked = entry["stableBlocked"]
            if binary is None:
                blocked.append("stable requires --binary (no bare PASS)")
            if capabilities is None:
                blocked.append("stable requires an external capabilities "
                               "document, not the manifest baseline (no bare PASS)")
            if not report["revision"]["known"] or report["revision"]["dirty"]:
                blocked.append("revision unknown or dirty")
            if expected is None:
                blocked.append("expected revision unavailable (no git HEAD)")
            elif (report["revision"]["binary"] is not None
                    and short_revision(report["revision"]["binary"])
                    != expected[:SHORT_SHA_LEN].lower()):
                blocked.append("binary revision mismatches expected HEAD")
            for cap in required:
                if served_caps.get(cap) is not True:
                    blocked.append(f"required capability absent or false: {cap}")
            errors.extend(f"stable-blocked {pid}: {reason}" for reason in blocked)

    report["verdict"] = "FAIL" if errors else "PASS"
    return report


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--manifest", default="deploy/install-manifest.json")
    parser.add_argument("--repo-root", default=None,
                        help="default: parent of the manifest directory")
    parser.add_argument("--binary", default=None, help="built hodei-boards binary")
    parser.add_argument("--capabilities-url", default=None)
    parser.add_argument("--capabilities-json", default=None)
    parser.add_argument("--discover-url", default=None)
    parser.add_argument("--discover-json", default=None)
    parser.add_argument("--expect-revision", default=None,
                        help="full or short SHA the binary must carry")
    parser.add_argument("--json", action="store_true", help="print JSON report")
    args = parser.parse_args(argv)

    manifest_path = Path(args.manifest)
    repo_root = Path(args.repo_root or manifest_path.resolve().parent.parent)
    capabilities = discover_doc = None
    try:
        if args.capabilities_url:
            capabilities = fetch_json(args.capabilities_url)
        elif args.capabilities_json:
            capabilities = load_json_file(Path(args.capabilities_json))
        if args.discover_url:
            discover_doc = fetch_json(args.discover_url)
        elif args.discover_json:
            discover_doc = load_json_file(Path(args.discover_json))
    except (OSError, json.JSONDecodeError, urllib.error.URLError) as error:
        print(f"error: cannot load external document: {error}", file=sys.stderr)
        return 2

    report = validate(manifest_path, repo_root, binary=args.binary,
                      capabilities=capabilities, discover_doc=discover_doc,
                      expect_revision=args.expect_revision)
    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    else:
        print(f"install-manifest: {report['verdict']}")
        print(f"  revision: expected={report['revision']['expectedHead']} "
              f"binary={report['revision']['binary']} api={report['revision']['api']} "
              f"discover={report['revision'].get('discover')}")
        print(f"  capabilities source: {report['capabilitiesSource']}")
        for profile in report["profiles"]:
            print(f"  profile {profile['id']}: channel={profile['channel']}")
        for error in report["errors"]:
            print(f"  error: {error}")
    return 0 if report["verdict"] == "PASS" else 1


if __name__ == "__main__":
    raise SystemExit(main())
