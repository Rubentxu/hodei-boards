#!/usr/bin/env python3
"""npm tarball lane for external consumption (HDB-284/KUBE-08).

Single reproducible command that proves the TypeScript SDK can
be consumed from a packed tarball, without trusting the caller:

- Node, npm and TypeScript are the pinned ones (engines range in
  ``crates/hodei-boards/sdk/package.json`` and the exact
  ``typescript`` devDependency); any drift aborts before packing
  with an actionable reason, never a cryptic crash.
- The tarball comes from the explicit ``files`` whitelist in the
  manifest: no secrets, fixtures, tests, sources or absolute
  developer paths are shipped, and no install lifecycle script
  exists that could run on the consumer.
- The packed tarball is installed offline (zero dependencies)
  into a clean consumer directory and a minimal example is
  compiled with ``tsc --strict`` against the exported types.
- AC2 negative paths are exercised through the installed
  package: a missing ``hodei-boards`` CLI yields
  ``CLI_NOT_FOUND`` with the remedy, and an unsupported catalog
  version yields ``INCOMPATIBLE_VERSION``; both exit non-zero.

Run ``python3 scripts/npm_pack_check.py --check-only`` to run
the version and manifest preconditions without packing. Nothing
here publishes: reserving the package name on the registry is a
human step (see the SDK README).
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
from datetime import datetime, timezone
from pathlib import Path

SDK_REL = "crates/hodei-boards/sdk"
INSTALL_SCRIPTS = ("preinstall", "install", "postinstall", "prepare")
SECRET_PATTERNS = (
    (
        "known-secret-prefix",
        re.compile(
            r"\b(?:sk-[A-Za-z0-9_-]{8,}|gh[pousr]_[A-Za-z0-9]{10,}"
            r"|AKIA[0-9A-Z]{16}|eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+)\b"
        ),
    ),
    ("bearer-token", re.compile(r"\bBearer\s+[A-Za-z0-9._~+/=-]{10,}", re.I)),
    (
        "credential-assignment",
        re.compile(
            r"(?i)\b(?:api[_-]?key|access[_-]?token|refresh[_-]?token"
            r"|password|passwd|secret|private[_-]?key)\b\s*[:=]\s*[\"'][^\"'\s]{4,}[\"']"
        ),
    ),
)
ABSOLUTE_PATH_PATTERN = re.compile(
    r"(?<![\w.])/(?:home|var|Users|opt|srv|mnt)/[^\s\"':)\]]*"
)
VERSION_TRIPLE = re.compile(r"(\d+)\.(\d+)\.(\d+)")


class PackCheckError(Exception):
    """A fail-closed rejection carrying a stable machine reason."""

    def __init__(self, reason, detail):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail


def run_command(cmd, cwd=None, env=None):
    """Run a command, returning (exit_code, stdout, stderr) as text."""
    proc = subprocess.run(
        [str(part) for part in cmd],
        cwd=str(cwd) if cwd else None,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    return proc.returncode, proc.stdout, proc.stderr


def relativize(text, repo, sdk_dir):
    """Replace absolute developer paths with relative placeholders."""
    out = text
    for base in (str(sdk_dir), str(repo), str(Path.home())):
        if base and base != "/":
            out = out.replace(base + "/", "").replace(base, ".")
    return out


def parse_version(text):
    """First X.Y.Z triple in `text` as an int tuple, or None."""
    match = VERSION_TRIPLE.search(text or "")
    if not match:
        return None
    return tuple(int(part) for part in match.groups())


def _compare(version, op, target):
    if op in ("", "="):
        return version == target
    if op == ">=":
        return version >= target
    if op == ">":
        return version > target
    if op == "<=":
        return version <= target
    if op == "<":
        return version < target
    if op == "^":
        upper = (target[0] + 1, 0, 0) if target[0] > 0 else (0, target[1] + 1, 0)
        return target <= version < upper
    if op == "~":
        return target <= version < (target[0], target[1] + 1, 0)
    return False


def satisfies_range(version, range_text):
    """Whether `version` (X.Y.Z tuple) satisfies an engines range.

    Supports space-separated comparators (`>=24.21.0 <25.0.0`),
    caret/tilde, exact pins and `||` alternatives.
    """
    if version is None or not range_text:
        return False
    for alternative in str(range_text).split("||"):
        comparators = []
        ok = True
        for token in alternative.split():
            match = re.fullmatch(r"(>=|<=|>|<|=|\^|~)?(.+)", token)
            if not match:
                ok = False
                break
            target = parse_version(match.group(2))
            if target is None:
                ok = False
                break
            comparators.append((match.group(1) or "", target))
        if ok and comparators and all(
            _compare(version, op, target) for op, target in comparators
        ):
            return True
    return False


def format_version(version):
    return ".".join(str(part) for part in version) if version else "unknown"


def scan_text(text):
    """Labels of secret/absolute-path patterns found in `text`."""
    hits = []
    for label, pattern in SECRET_PATTERNS:
        if pattern.search(text):
            hits.append(f"secret:{label}")
    if ABSOLUTE_PATH_PATTERN.search(text):
        hits.append("absolute-path")
    return hits


def forbidden_members(names):
    """Tarball member paths that must never ship (AC2 exclusion)."""
    bad = []
    for name in names:
        parts = [part for part in name.split("/") if part not in ("", ".")]
        base = parts[-1] if parts else ""
        if (
            name.startswith("/")
            or ".." in parts
            or any(part in ("node_modules", ".git", "fixtures", "fixture") for part in parts)
            or base.startswith(".env")
            or ".test." in base
            or base.endswith(".tgz")
            or (base.endswith(".ts") and not base.endswith(".d.ts"))
        ):
            bad.append(name)
    return bad


def expected_members(manifest, sdk_dir):
    """Exact tarball member set: whitelist plus npm auto-includes."""
    members = {"package.json"}
    for entry in manifest.get("files") or []:
        members.add(entry)
    for candidate in ("README.md", "LICENSE"):
        if (Path(sdk_dir) / candidate).is_file():
            members.add(candidate)
    return members


def validate_manifest(manifest, sdk_dir):
    """Publish-readiness errors in the manifest ([] when clean)."""
    errors = []
    if manifest.get("private") is True:
        errors.append("manifest is private:true; remove it to publish")
    for field in ("name", "version", "license", "author", "engines", "files", "exports", "types"):
        if field not in manifest:
            errors.append(f"manifest misses {field}")
    scripts = manifest.get("scripts") or {}
    for name in INSTALL_SCRIPTS:
        if name in scripts:
            errors.append(f"install lifecycle script present: {name}")
    if "dependencies" in manifest and manifest["dependencies"]:
        errors.append("runtime dependencies present; tarball must install offline")
    if not (Path(sdk_dir) / "LICENSE").is_file():
        errors.append("LICENSE file missing from the package root")
    return errors


def export_targets(manifest):
    """Every types/import/default file referenced by `exports`."""
    targets = []

    def collect(node):
        if isinstance(node, dict):
            for key in ("types", "import", "default"):
                value = node.get(key)
                if isinstance(value, str) and value.startswith("./"):
                    targets.append(value[2:])
        elif isinstance(node, str) and node.startswith("./") and node != "./package.json":
            targets.append(node[2:])

    for entry in (manifest.get("exports") or {}).values():
        collect(entry)
    return sorted(set(targets))


def resolve_tsc(sdk_dir):
    """Local devDependency tsc when installed, else the PATH one."""
    local = Path(sdk_dir) / "node_modules" / ".bin" / "tsc"
    if local.is_file():
        return str(local)
    found = shutil.which("tsc")
    return found


def preflight(repo, sdk_dir, manifest):
    """Version pins and manifest gates, before any build runs."""
    errors = validate_manifest(manifest, sdk_dir)
    if errors:
        raise PackCheckError("manifest-invalid", "; ".join(errors))
    engines = ((manifest.get("engines") or {}).get("node") or "").strip()
    node_bin = shutil.which("node")
    if node_bin is None:
        raise PackCheckError(
            "node-missing",
            "node not found on PATH; install Node satisfying "
            f"engines.node '{engines}' (see the SDK README)",
        )
    code, out, _ = run_command([node_bin, "--version"])
    node_version = parse_version(out) if code == 0 else None
    if not satisfies_range(node_version, engines):
        raise PackCheckError(
            "node-version-incompatible",
            f"node {format_version(node_version) or out.strip()} does not satisfy "
            f"engines.node '{engines}'; use a Node 24.21.x toolchain",
        )
    npm_bin = shutil.which("npm")
    if npm_bin is None:
        raise PackCheckError("npm-missing", "npm not found on PATH; install npm with Node")
    code, out, _ = run_command([npm_bin, "--version"])
    npm_version = out.strip() if code == 0 else "unknown"
    tsc_bin = resolve_tsc(sdk_dir)
    pin = ((manifest.get("devDependencies") or {}).get("typescript") or "").strip()
    if tsc_bin is None:
        raise PackCheckError(
            "tsc-missing",
            f"tsc not found; install the pinned TypeScript {pin} "
            "(npm install in the SDK directory, or the Node 24.21 toolchain)",
        )
    code, out, _ = run_command([tsc_bin, "--version"])
    tsc_version = parse_version(out) if code == 0 else None
    if pin and (tsc_version is None or format_version(tsc_version) != pin):
        raise PackCheckError(
            "typescript-version-mismatch",
            f"tsc reports {format_version(tsc_version)} but the manifest pins "
            f"typescript {pin}; align the toolchain before packing",
        )
    return {
        "node": format_version(node_version),
        "npm": npm_version,
        "tsc": tsc_bin,
        "typescript": format_version(tsc_version),
        "engines_node": engines,
        "typescript_pin": pin,
    }


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def inspect_tarball(tarball, manifest, sdk_dir, repo):
    """Whitelist, exclusion and content scan of the packed tarball."""
    with tarfile.open(tarball) as archive:
        members = archive.getmembers()
        names = []
        contents = {}
        for member in members:
            rel = member.name[len("package/"):] if member.name.startswith("package/") else member.name
            names.append(rel)
            if member.issym() or member.islnk():
                raise PackCheckError(
                    "tarball-link", f"link member in tarball: {rel}"
                )
            extracted = archive.extractfile(member)
            if extracted is not None and member.isfile():
                contents[rel] = extracted.read().decode(errors="replace")
    bad = forbidden_members(names)
    if bad:
        raise PackCheckError(
            "tarball-forbidden-member", "forbidden members: " + ", ".join(sorted(bad))
        )
    expected = expected_members(manifest, sdk_dir)
    if set(names) != expected:
        detail = (
            f"missing={sorted(expected - set(names))} "
            f"unexpected={sorted(set(names) - expected)}"
        )
        raise PackCheckError("tarball-listing-mismatch", detail)
    for rel, text in contents.items():
        hits = scan_text(text)
        literal_hits = []
        for base in (str(sdk_dir), str(repo)):
            if base != "/" and base in text:
                literal_hits.append("absolute-path")
        hits = sorted(set(hits + literal_hits))
        if hits:
            raise PackCheckError(
                "tarball-secret", f"{rel}: {', '.join(hits)}"
            )
    shipped_manifest = json.loads(contents.get("package.json") or "{}")
    if shipped_manifest.get("private") is True:
        raise PackCheckError("manifest-invalid", "shipped manifest is private:true")
    for target in export_targets(shipped_manifest):
        if target not in names:
            raise PackCheckError(
                "exports-target-missing", f"exports target not shipped: {target}"
            )
    return sorted(names)


CONSUMER_MAIN = """import {
  BoardsClient,
  CAPABILITIES,
  CATALOG_SCHEMA_VERSION,
  CliTransport,
  type BoardsTransport,
} from "hodei-boards-sdk";
import type { RecipePreviewCall } from "hodei-boards-sdk/recipe";
import type { CapabilityManifestEntry } from "hodei-boards-sdk/generated/boards";

const transport: BoardsTransport = new CliTransport("hodei-boards");
const client = new BoardsClient(transport, ".");
const version: number = CATALOG_SCHEMA_VERSION;
const entries: CapabilityManifestEntry[] = [...CAPABILITIES];
const recipeShape: Pick<RecipePreviewCall, "catalogVersion" | "actor"> = {
  catalogVersion: version,
  actor: "consumer-check",
};
void client;
void entries;
void recipeShape;
"""

CONSUMER_DIAG_CLI = """import { BoardsClient, BoardsError, CliTransport } from "hodei-boards-sdk";

const binary = process.env.HODEI_BOARDS_BIN ?? "hodei-boards";
const client = new BoardsClient(new CliTransport(binary), process.cwd());
try {
  client.explainDestination(process.cwd());
  console.log("UNEXPECTED-SUCCESS");
  process.exit(0);
} catch (error) {
  if (error instanceof BoardsError) {
    console.log(`CODE=${error.code}`);
    console.log(`MESSAGE=${error.message}`);
    process.exit(3);
  }
  throw error;
}
"""

CONSUMER_DIAG_VERSION = """import { BoardsClient, CliTransport } from "hodei-boards-sdk";

const client = new BoardsClient(new CliTransport("hodei-boards"), process.cwd());
try {
  client.discover({ version: 999999 });
  console.log("UNEXPECTED-SUCCESS");
  process.exit(0);
} catch (error) {
  console.log(`CODE=${error.code}`);
  console.log(`MESSAGE=${error.message}`);
  process.exit(3);
}
"""


def catalog_version(sdk_dir):
    text = (Path(sdk_dir) / "generated" / "boards.ts").read_text()
    match = re.search(r"CATALOG_SCHEMA_VERSION\s*=\s*(\d+)", text)
    return match.group(1) if match else "1"


def consumer_checks(tarball, facts, sdk_dir, repo):
    """Offline install, strict compile and AC2 diagnostics."""
    checks = {}
    consumer = Path(tempfile.mkdtemp(prefix="hdb284-consumer-"))
    try:
        (consumer / "package.json").write_text(
            json.dumps(
                {"name": "hdb284-consumer-check", "private": True, "type": "module"},
                indent=2,
            )
            + "\n"
        )
        (consumer / "tsconfig.json").write_text(
            json.dumps(
                {
                    "compilerOptions": {
                        "target": "ES2022",
                        "module": "NodeNext",
                        "moduleResolution": "NodeNext",
                        "lib": ["ES2022"],
                        "strict": True,
                        "noEmit": True,
                        "skipLibCheck": False,
                        "forceConsistentCasingInFileNames": True,
                    },
                    "include": ["main.ts"],
                },
                indent=2,
            )
            + "\n"
        )
        (consumer / "main.ts").write_text(CONSUMER_MAIN)
        (consumer / "diag-cli.mjs").write_text(CONSUMER_DIAG_CLI)
        (consumer / "diag-version.mjs").write_text(CONSUMER_DIAG_VERSION)
        code, out, err = run_command(
            [
                "npm", "install", "--offline", "--no-audit", "--no-fund",
                "--engine-strict", str(tarball),
            ],
            cwd=consumer,
        )
        if code != 0:
            detail = relativize((err or out).strip(), repo, sdk_dir)
            tail = detail.splitlines()[-1:] or ["npm install failed"]
            raise PackCheckError("consumer-install-failed", tail[0])
        checks["consumer_install_offline"] = True
        code, out, err = run_command([facts["tsc"], "-p", "tsconfig.json"], cwd=consumer)
        if code != 0:
            detail = relativize((err or out).strip(), repo, sdk_dir)
            tail = detail.splitlines()[:2] or ["tsc failed"]
            raise PackCheckError("consumer-strict-compile-failed", " ".join(tail))
        checks["consumer_strict_compile"] = True
        env = dict(os.environ)
        env["HODEI_BOARDS_BIN"] = "/nonexistent/hdb284-missing-hodei-boards"
        code, out, _ = run_command(
            ["node", "diag-cli.mjs"], cwd=consumer, env=env
        )
        if (
            code != 3
            or "CODE=CLI_NOT_FOUND" not in out
            or "HODEI_BOARDS_BIN" not in out
        ):
            raise PackCheckError(
                "ac2-missing-cli",
                f"exit={code} output={relativize(out.strip(), repo, sdk_dir)[:200]}",
            )
        checks["ac2_missing_cli"] = True
        code, out, _ = run_command(["node", "diag-version.mjs"], cwd=consumer)
        supported = catalog_version(sdk_dir)
        if (
            code != 3
            or "CODE=INCOMPATIBLE_VERSION" not in out
            or f"supported version is {supported}" not in out
        ):
            raise PackCheckError(
                "ac2-incompatible-version",
                f"exit={code} output={relativize(out.strip(), repo, sdk_dir)[:200]}",
            )
        checks["ac2_incompatible_version"] = True
    finally:
        shutil.rmtree(consumer, ignore_errors=True)
    return checks


def build_and_pack(repo, sdk_dir, manifest, facts, out_dir):
    """Fresh tsc build, npm pack from the whitelist, tarball proof."""
    dist = Path(sdk_dir) / "dist"
    if dist.is_dir():
        shutil.rmtree(dist)
    code, out, err = run_command(
        [facts["tsc"], "-p", "tsconfig.json"], cwd=sdk_dir
    )
    if code != 0:
        detail = relativize((err or out).strip(), repo, sdk_dir)
        tail = detail.splitlines()[-1:] or ["tsc failed"]
        raise PackCheckError("build-failed", tail[0])
    for target in export_targets(manifest):
        if not (Path(sdk_dir) / target).is_file():
            raise PackCheckError(
                "build-missing-target", f"build did not emit {target}"
            )
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    code, out, err = run_command(
        ["npm", "pack", "--json", "--pack-destination", str(out_dir)],
        cwd=sdk_dir,
    )
    if code != 0:
        detail = relativize((err or out).strip(), repo, sdk_dir)
        tail = detail.splitlines()[-1:] or ["npm pack failed"]
        raise PackCheckError("pack-failed", tail[0])
    tarballs = sorted(out_dir.glob("*.tgz"), key=lambda p: p.stat().st_mtime)
    if not tarballs:
        raise PackCheckError("pack-failed", "npm pack produced no tarball")
    return tarballs[-1]


def default_repo():
    """Repository root derived from this script's location."""
    return Path(__file__).resolve().parent.parent


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo", default=str(default_repo()), help="repository root")
    parser.add_argument(
        "--sdk-dir",
        default=None,
        help=f"SDK directory (default: <repo>/{SDK_REL})",
    )
    parser.add_argument(
        "--out-dir",
        default=None,
        help="tarball output directory (default: <repo>/target/hdb284)",
    )
    parser.add_argument(
        "--receipt",
        default=None,
        help="receipt path (default: <out-dir>/hdb284-receipt.json)",
    )
    parser.add_argument(
        "--check-only",
        action="store_true",
        help="run version and manifest preconditions without packing",
    )
    args = parser.parse_args(argv)
    repo = Path(args.repo)
    sdk_dir = Path(args.sdk_dir) if args.sdk_dir else repo / SDK_REL
    manifest_path = sdk_dir / "package.json"
    if not manifest_path.is_file():
        print(
            f"HDB284-FAIL reason=manifest-missing detail={manifest_path} not found",
            file=sys.stderr,
        )
        return 1
    manifest = json.loads(manifest_path.read_text())
    out_dir = Path(args.out_dir) if args.out_dir else repo / "target" / "hdb284"
    receipt_path = (
        Path(args.receipt) if args.receipt else out_dir / "hdb284-receipt.json"
    )
    try:
        facts = preflight(repo, sdk_dir, manifest)
    except PackCheckError as exc:
        print(f"HDB284-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    if args.check_only:
        print(
            "HDB284-PASS check-only "
            f"node={facts['node']} npm={facts['npm']} "
            f"typescript={facts['typescript']} engines_node={facts['engines_node']}"
        )
        return 0
    try:
        tarball = build_and_pack(repo, sdk_dir, manifest, facts, out_dir)
        members = inspect_tarball(tarball, manifest, sdk_dir, repo)
        checks = consumer_checks(tarball, facts, sdk_dir, repo)
    except PackCheckError as exc:
        print(f"HDB284-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    tarball_info = {
        "file": tarball.name,
        "sha256": sha256_file(tarball),
        "size_bytes": tarball.stat().st_size,
        "files": members,
    }
    receipt = {
        "task": "HDB-284",
        "built_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "package": f"{manifest.get('name')}@{manifest.get('version')}",
        "node": facts["node"],
        "npm": facts["npm"],
        "typescript": facts["typescript"],
        "engines_node": facts["engines_node"],
        "typescript_pin": facts["typescript_pin"],
        "tarball": tarball_info,
        "checks": {
            "preflight": True,
            "build": True,
            "tarball_whitelist_and_scan": True,
            **checks,
        },
        "result": "PASS",
    }
    receipt_path.parent.mkdir(parents=True, exist_ok=True)
    receipt_path.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n")
    print(
        "HDB284-PASS pack "
        f"package={receipt['package']} node={receipt['node']} "
        f"typescript={receipt['typescript']} tarball={tarball.name} "
        f"sha256={tarball_info['sha256']}"
    )
    print(f"HDB284 receipt written to {receipt_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())



