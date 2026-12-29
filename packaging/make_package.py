#!/usr/bin/env python3
"""Build the installable release package for HDB-283 (KUBE-06).

The package is produced from the build-once lane (HDB-279) only: this
script consumes the receipt written by ``scripts/build_once.py`` and
never recomputes a build identity in parallel. It refuses to package
when the binary bytes do not hash to the receipt artifact SHA-256, when
the binary ``--version`` line does not carry the receipt version,
revision and release profile, or when the receipt claims a dirty tree.

Layout of the produced package directory (and tarball root)::

    bin/hodei-boards
    build-receipt.json            copy of the build-once receipt
    package-manifest.json         per-file SHA-256 manifest (written last)
    share/hodei-boards/web/...    web bundle assets (also embedded)
    share/hodei-boards/completions/...
    share/hodei-boards/legal/...  LICENSE, NOTICE-web.md, Geist-OFL.txt
    share/hodei-boards/utilities/...  backup/restore/install/uninstall/rollback

Integrity model, stated honestly: the repository has no cryptographic
signing infrastructure (HDB-28 packaging shipped none), so the package
carries no signature. Integrity is pinned by the per-file SHA-256
manifest and by the embedded build-once receipt, whose artifact hash,
source SHA and Cargo.lock hash the installer cross-checks before
touching the destination. An operator who needs an external anchor
pins the SHA-256 of ``package-manifest.json`` out of band; this script
prints it. No key material is created or stored anywhere.

Usage:
    python3 packaging/make_package.py \
        --binary <target/x86_64-unknown-linux-gnu/release/hodei-boards> \
        --receipt <hdb279-receipt.json> \
        --out <package-dir> [--tarball <package.tar.gz>]
"""

import argparse
import gzip
import hashlib
import io
import json
import re
import shutil
import stat
import subprocess
import sys
import tarfile
from pathlib import Path

VERSION_LINE = re.compile(
    r"^hodei-boards (?P<version>\S+) "
    r"\(revision (?P<revision>[0-9a-f]{12})(?P<dirty>-dirty)?, "
    r"profile (?P<profile>\S+)\)$"
)
SHA256_HEX = re.compile(r"^[0-9a-f]{64}$")

COMPLETIONS = {
    "hodei-boards.bash": "share/hodei-boards/completions/hodei-boards.bash",
    "_hodei-boards": "share/hodei-boards/completions/_hodei-boards",
    "hodei-boards.fish": "share/hodei-boards/completions/hodei-boards.fish",
    "hodei-boards.ps1": "share/hodei-boards/completions/hodei-boards.ps1",
}
UTILITIES = ["backup.sh", "restore.sh", "install.sh", "uninstall.sh", "rollback.sh"]


class PackageError(Exception):
    def __init__(self, reason, detail):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def parse_version_line(line):
    match = VERSION_LINE.match(line.strip())
    if not match:
        return None
    return {
        "version": match.group("version"),
        "revision": match.group("revision"),
        "dirty": bool(match.group("dirty")),
        "profile": match.group("profile"),
    }


def copy_preserving(src, dst, mode=None):
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src, dst)
    if mode is not None:
        dst.chmod(mode)


def build_package(repo, binary, receipt_path, out_dir):
    """Assemble the package tree; return the manifest dict."""
    repo = Path(repo)
    binary = Path(binary)
    receipt_path = Path(receipt_path)
    out_dir = Path(out_dir)
    if out_dir.exists() and any(out_dir.iterdir()):
        raise PackageError("out-not-empty", f"{out_dir} exists and is not empty")
    if not binary.is_file():
        raise PackageError("binary-missing", f"{binary} was not produced")
    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise PackageError("receipt-unreadable", f"cannot read receipt: {exc}") from exc
    if receipt.get("dirty") is not False or receipt.get("profile") != "release":
        raise PackageError(
            "receipt-not-release",
            f"receipt profile={receipt.get('profile')!r} dirty={receipt.get('dirty')!r}; "
            "only a clean release build-once receipt can be packaged",
        )
    artifact_sha = (receipt.get("artifact") or {}).get("sha256", "")
    if not SHA256_HEX.match(artifact_sha or ""):
        raise PackageError("receipt-bad-hash", "receipt artifact sha256 is not SHA-256 hex")
    if sha256_file(binary) != artifact_sha:
        raise PackageError(
            "binary-receipt-mismatch",
            "binary bytes do not hash to the receipt artifact SHA-256",
        )
    proc = subprocess.run(
        [str(binary), "--version"], capture_output=True, text=True, timeout=30, check=False
    )
    identity = parse_version_line(proc.stdout) if proc.returncode == 0 else None
    source_sha = receipt.get("source_sha", "")
    if identity is None:
        raise PackageError("identity-unreadable", "binary --version has an unrecognised shape")
    if (
        identity["version"] != receipt.get("version")
        or identity["revision"] != source_sha[:12]
        or identity["profile"] != "release"
        or identity["dirty"]
    ):
        raise PackageError(
            "identity-mismatch",
            f"binary identity {identity} does not match receipt "
            f"version={receipt.get('version')} source_sha={source_sha[:12]}",
        )

    out_dir.mkdir(parents=True, exist_ok=True)
    copy_preserving(binary, out_dir / "bin" / "hodei-boards", 0o755)
    copy_preserving(receipt_path, out_dir / "build-receipt.json")

    web_src = repo / "crates" / "hodei-boards" / "assets" / "web"
    web_dst = out_dir / "share" / "hodei-boards" / "web"
    for member in sorted(web_src.rglob("*")):
        if member.is_file():
            copy_preserving(member, web_dst / member.relative_to(web_src))

    completions_src = repo / "crates" / "hodei-boards" / "assets" / "completions"
    for name, rel in COMPLETIONS.items():
        copy_preserving(completions_src / name, out_dir / rel)

    legal_dst = out_dir / "share" / "hodei-boards" / "legal"
    copy_preserving(repo / "LICENSE", legal_dst / "LICENSE")
    copy_preserving(web_src / "NOTICE.md", legal_dst / "NOTICE-web.md")
    copy_preserving(web_src / "Geist-OFL.txt", legal_dst / "Geist-OFL.txt")

    utilities_dst = out_dir / "share" / "hodei-boards" / "utilities"
    for name in UTILITIES:
        copy_preserving(repo / "packaging" / name, utilities_dst / name, 0o755)
    readme = repo / "packaging" / "README.md"
    if readme.is_file():
        copy_preserving(readme, utilities_dst / "README.md")

    files = []
    for member in sorted(out_dir.rglob("*")):
        if member.is_file():
            rel = member.relative_to(out_dir).as_posix()
            files.append(
                {
                    "path": rel,
                    "sha256": sha256_file(member),
                    "bytes": member.stat().st_size,
                    "mode": oct(stat.S_IMODE(member.stat().st_mode))[2:].zfill(4),
                }
            )
    receipt_sha = sha256_file(out_dir / "build-receipt.json")
    version = receipt["version"]
    revision = source_sha[:12]
    manifest = {
        "tool": "hodei-boards packaging/make_package.py",
        "task": "HDB-283",
        "product": "hodei-boards",
        "version": version,
        "revision": revision,
        "sourceSha": source_sha,
        "profile": "release",
        "versionLabel": f"{version}-{revision}",
        "platform": {
            "os": "linux",
            "arch": "x86_64",
            "targetTriple": receipt["target"],
        },
        "requirements": {
            "os": "linux",
            "arch": "x86_64",
            "targetTriple": receipt["target"],
            "glibcRequired": receipt["glibc_required"],
            "glibcBasis": receipt.get("glibc_required_basis"),
            "python3": ">=3.8 (installer and backup/restore verification)",
            "network": "none",
        },
        "buildOnce": {
            "receiptSha256": receipt_sha,
            "artifactSha256": artifact_sha,
            "cargoLockSha256": receipt.get("cargo_lock_sha256"),
            "rustcRelease": receipt.get("rustc_release"),
            "toolchainPin": receipt.get("toolchain_pin"),
        },
        "integrity": {
            "kind": "sha256-manifest",
            "signature": (
                "none: the repository has no cryptographic signing key "
                "infrastructure (HDB-28 shipped none); integrity is "
                "pinned by this per-file SHA-256 manifest and the "
                "embedded build-once receipt. Pin the SHA-256 of "
                "package-manifest.json out of band for an external anchor."
            ),
        },
        "install": {
            "layout": "prefix/versions/<versionLabel>/ with prefix/current symlink and prefix/bin/hodei-boards symlink",
            "installer": "packaging/install.sh",
            "rollback": "packaging/rollback.sh",
            "uninstall": "packaging/uninstall.sh",
        },
        "files": files,
    }
    (out_dir / "package-manifest.json").write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    return manifest


def write_tarball(package_dir, tarball_path):
    """Deterministic .tar.gz: sorted names, fixed timestamps/owners."""
    package_dir = Path(package_dir)
    members = sorted(p for p in package_dir.rglob("*") if p.is_file())
    raw = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as gz:
        with tarfile.open(fileobj=gz, mode="w") as tar:
            for member in members:
                rel = member.relative_to(package_dir).as_posix()
                info = tar.gettarinfo(str(member), arcname=rel)
                info.mtime = 0
                info.uid = 0
                info.gid = 0
                info.uname = ""
                info.gname = ""
                with open(member, "rb") as handle:
                    tar.addfile(info, handle)
    Path(tarball_path).write_bytes(raw.getvalue())
    return sha256_file(tarball_path)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", required=True, help="release binary from build-once")
    parser.add_argument("--receipt", required=True, help="build-once receipt JSON")
    parser.add_argument("--out", required=True, help="package directory to create")
    parser.add_argument("--tarball", default=None, help="optional deterministic .tar.gz")
    parser.add_argument(
        "--repo",
        default=str(Path(__file__).resolve().parent.parent),
        help="repository root holding assets and packaging/",
    )
    args = parser.parse_args(argv)
    try:
        manifest = build_package(args.repo, args.binary, args.receipt, args.out)
    except PackageError as exc:
        print(f"HDB283-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    manifest_path = Path(args.out) / "package-manifest.json"
    print(
        "HDB283-PASS package "
        f"version={manifest['version']} revision={manifest['revision']} "
        f"target={manifest['platform']['targetTriple']} "
        f"glibc_required={manifest['requirements']['glibcRequired']} "
        f"files={len(manifest['files'])} "
        f"manifest_sha256={sha256_file(manifest_path)}"
    )
    if args.tarball:
        print(f"HDB283 tarball sha256={write_tarball(args.out, args.tarball)} path={args.tarball}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
