#!/usr/bin/env python3
"""Build-once lane with verifiable identity (HDB-279).

PipelineK owns the local CI lane; this script is the single,
non-omittable build entry point for the release binary. It exists so
that a release artifact always answers, without trusting the caller:

- Was it built from a clean tree at a known source SHA?
- Was the pinned toolchain the one that built it?
- Does the Cargo cache in the target directory belong to the current
  Cargo.lock, or to another lock?
- Does the binary embed exactly that SHA and the release profile?
- What is the minimum glibc the binary itself requires?

Identity preconditions fail closed *before* any cargo invocation, and
the lane is wired in ``pipeline.kts`` without an impact-selection gate:
the HDB-141 selector may narrow test suites, but it can never skip
identity. A dirty tree, a cache recorded for another lock, or an
``--expect-sha`` that does not match HEAD therefore abort the lane
even when the change would otherwise be covered by accredited pilot
evidence.

The build itself is ``cargo build --locked --offline --release
--target x86_64-unknown-linux-gnu`` over the already verified local
dependencies: ``--locked`` freezes Cargo.lock exactly as committed
and ``--offline`` forbids any network resolution. On success the
script writes a JSON receipt (artifact SHA-256, embedded version and
revision, profile, target triple, rustc/cargo versions, toolchain
pin, Cargo.lock SHA-256 and the glibc floor detected in the binary).
The binary itself is never committed; the receipt is the durable
evidence. ``glibc_required`` is the highest ``GLIBC_x.y`` symbol
version the binary references (its proven floor); ``glibc_build_env``
is only the build machine context, reported separately. The receipt
states the basis honestly in ``glibc_required_basis``: symbol
inspection alone, or symbol inspection corroborated by runtime
probes (``--glibc-runtime-images``) that execute the binary inside
container images bracketing the floor.

Run ``python3 scripts/build_once.py --check-only`` to exercise every
identity precondition without building.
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
from datetime import datetime, timezone
from pathlib import Path

DEFAULT_TARGET = "x86_64-unknown-linux-gnu"
MARKER_NAME = ".hdb279-lock-sha256"
ARTIFACT_NAME = "hodei-boards"
VERSION_LINE = re.compile(
    r"^hodei-boards (?P<version>\S+) "
    r"\(revision (?P<revision>[0-9a-f]{12})(?P<dirty>-dirty)?, "
    r"profile (?P<profile>\S+)\)$"
)
GLIBC_SYMBOL = re.compile(r"(?<![A-Z])GLIBC_(\d+)\.(\d+)")
SHA256_HEX = re.compile(r"^[0-9a-f]{64}$")


class BuildOnceError(Exception):
    """A fail-closed rejection carrying a stable machine reason."""

    def __init__(self, reason, detail):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail


def run_command(cmd, cwd=None, env=None, input_data=None):
    """Run a command, returning (exit_code, stdout, stderr) as text."""
    if input_data is not None:
        proc = subprocess.run(
            cmd,
            cwd=str(cwd) if cwd else None,
            env=env,
            input=input_data,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        return (
            proc.returncode,
            proc.stdout.decode(errors="replace"),
            proc.stderr.decode(errors="replace"),
        )
    proc = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    return proc.returncode, proc.stdout, proc.stderr


def git_output(repo, args):
    """Trimmed stdout of a git call in `repo`, or None on any failure."""
    code, out, _ = run_command(["git", "-C", str(repo), *args])
    if code != 0:
        return None
    return out.strip()


def head_sha(repo):
    """Full lowercase HEAD SHA, or None when HEAD is unusable."""
    sha = git_output(repo, ["rev-parse", "--verify", "HEAD"])
    if sha is None:
        return None
    sha = sha.strip().lower()
    if len(sha) != 40 or not all(c in "0123456789abcdef" for c in sha):
        return None
    return sha


def porcelain(repo):
    """`git status --porcelain` output, or None when the probe fails."""
    return git_output(repo, ["status", "--porcelain"])


def parse_toolchain_pin(repo):
    """Channel pinned by rust-toolchain.toml in `repo`, or None."""
    pin_file = Path(repo) / "rust-toolchain.toml"
    if not pin_file.is_file():
        return None
    match = re.search(r'channel\s*=\s*"([^"]+)"', pin_file.read_text())
    return match.group(1) if match else None


def _neutral_env():
    """Environment without a caller-forced toolchain override."""
    env = dict(os.environ)
    env.pop("RUSTUP_TOOLCHAIN", None)
    return env


def rustc_release():
    """`release:` value of `rustc -vV` run outside any pin override."""
    code, out, _ = run_command(
        ["rustc", "-vV"], cwd=tempfile.gettempdir(), env=_neutral_env()
    )
    if code != 0:
        return None
    for line in out.splitlines():
        if line.startswith("release:"):
            return line.split(":", 1)[1].strip()
    return None


def cargo_version_line():
    """First line of `cargo --version`, or None when unavailable."""
    code, out, _ = run_command(
        ["cargo", "--version"], cwd=tempfile.gettempdir(), env=_neutral_env()
    )
    if code != 0 or not out.strip():
        return None
    return out.strip().splitlines()[0].strip()


def sha256_file(path):
    """Hex SHA-256 of a file's bytes."""
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def resolve_target_dir(repo):
    """Cargo target directory, falling back to <repo>/target."""
    code, out, _ = run_command(
        ["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline"],
        cwd=repo,
    )
    if code == 0:
        try:
            target = json.loads(out).get("target_directory")
        except json.JSONDecodeError:
            target = None
        if target:
            return Path(target)
    return Path(repo) / "target"


def marker_path(target_dir, triple):
    """Lock-cache identity marker for one target triple."""
    return Path(target_dir) / triple / MARKER_NAME


def check_lock_cache(target_dir, triple, lock_sha):
    """Reject a cache recorded for another Cargo.lock.

    Returns an error detail string, or None when reuse is admissible:
    no marker yet (first build in this target dir) or marker equal to
    the current lock hash.
    """
    marker = marker_path(target_dir, triple)
    if not marker.is_file():
        return None
    recorded = marker.read_text().strip().lower()
    if recorded != lock_sha:
        return (
            f"cache in {marker} was built for lock {recorded[:12]}... "
            f"but Cargo.lock hashes to {lock_sha[:12]}...; "
            "clean that target directory or use a dedicated CARGO_TARGET_DIR"
        )
    return None


def write_lock_marker(target_dir, triple, lock_sha):
    """Record the lock hash a successful build just consumed."""
    marker = marker_path(target_dir, triple)
    marker.parent.mkdir(parents=True, exist_ok=True)
    marker.write_text(lock_sha + "\n")


def parse_version_line(line):
    """Parse `--version` output, or None when the shape is foreign."""
    match = VERSION_LINE.match(line.strip())
    if not match:
        return None
    return {
        "version": match.group("version"),
        "revision": match.group("revision"),
        "dirty": bool(match.group("dirty")),
        "profile": match.group("profile"),
    }


def max_glibc_in_text(text):
    """Highest GLIBC_x.y referenced in `text`, or None when absent."""
    best = None
    for major, minor in GLIBC_SYMBOL.findall(text):
        candidate = (int(major), int(minor))
        if best is None or candidate > best:
            best = candidate
    if best is None:
        return None
    return f"{best[0]}.{best[1]}"


def max_glibc_version(binary):
    """Minimum glibc proven by the binary's own symbol references."""
    for cmd in (
        ["objdump", "-T", str(binary)],
        ["readelf", "--version-info", str(binary)],
    ):
        code, out, _ = run_command(cmd)
        if code == 0:
            found = max_glibc_in_text(out)
            if found is not None:
                return found
    return None


def glibc_build_env():
    """glibc version of the build machine (context, not proof)."""
    code, out, _ = run_command(["ldd", "--version"])
    if code != 0 or not out.strip():
        return None
    match = re.search(r"(\d+\.\d+)", out.splitlines()[0])
    return match.group(1) if match else None


def runtime_probe(binary, image):
    """Run the binary's --version inside a container image.

    Records the image's own glibc (from its ldd) and the probe exit
    code, so a receipt can show the floor was exercised at runtime
    -- for example failure under glibc 2.36 and success under 2.39 --
    instead of only inspected from symbol versions. A missing runner
    or image is recorded as data, never dressed up as a pass.
    """
    runner = shutil.which("podman") or shutil.which("docker")
    if runner is None:
        return {"image": image, "glibc": None, "exit_code": None, "output": "no container runner found"}
    _, ldd_out, _ = run_command([runner, "run", "--rm", "--entrypoint", "ldd", image, "--version"])
    first = ldd_out.strip().splitlines()[0] if ldd_out.strip() else ""
    match = re.search(r"(\d+\.\d+)", first)
    glibc = match.group(1) if match else None
    # The binary is streamed to a temporary path inside the
    # container: bind-mounting the host file loses the exec bit
    # under rootless podman (Permission denied), while a copied
    # file executes exactly as an installed binary would.
    code, out, err = run_command(
        [
            runner, "run", "--rm", "-i", "--entrypoint", "sh", image, "-c",
            "cat > /tmp/probe-bin && chmod +x /tmp/probe-bin && exec /tmp/probe-bin --version",
        ],
        input_data=Path(binary).read_bytes(),
    )
    lines = (out or err).strip().splitlines()
    return {
        "image": image,
        "glibc": glibc,
        "exit_code": code,
        "output": lines[0] if lines else "",
    }


def check_preconditions(repo, expect_sha, triple):
    """Every identity gate, in order, before cargo may run.

    Returns the facts the gate established; raises BuildOnceError with
    a stable reason on the first rejection.
    """
    source_sha = head_sha(repo)
    if source_sha is None:
        raise BuildOnceError("unknown-sha", "HEAD does not resolve to a commit")
    status = porcelain(repo)
    if status is None:
        raise BuildOnceError("dirty-tree", "git status probe failed; refusing to claim a clean tree")
    if status.strip():
        first = status.strip().splitlines()[0]
        raise BuildOnceError("dirty-tree", f"worktree is not clean (first entry: {first})")
    if expect_sha:
        expected = expect_sha.strip().lower()
        if (
            not expected
            or not all(c in "0123456789abcdef" for c in expected)
            or not source_sha.startswith(expected)
        ):
            raise BuildOnceError(
                "unknown-sha",
                f"expected SHA {expect_sha!r} does not match HEAD {source_sha[:12]}",
            )
    pin = parse_toolchain_pin(repo)
    release = rustc_release()
    if release is None:
        raise BuildOnceError("toolchain-mismatch", "rustc -vV did not report a release")
    if pin is not None and re.fullmatch(r"\d+\.\d+\.\d+", pin) and pin != release:
        raise BuildOnceError(
            "toolchain-mismatch",
            f"rust-toolchain.toml pins {pin} but rustc reports {release}",
        )
    lock_file = Path(repo) / "Cargo.lock"
    if not lock_file.is_file():
        raise BuildOnceError("lock-missing", "Cargo.lock is required for a locked build")
    lock_sha = sha256_file(lock_file)
    target_dir = resolve_target_dir(repo)
    cache_error = check_lock_cache(target_dir, triple, lock_sha)
    if cache_error is not None:
        raise BuildOnceError("lock-cache-mismatch", cache_error)
    return {
        "source_sha": source_sha,
        "expect_sha": expect_sha.strip().lower() if expect_sha else None,
        "toolchain_pin": pin,
        "rustc_release": release,
        "cargo_lock_sha256": lock_sha,
        "target_dir": target_dir,
    }


def build_and_receipt(repo, facts, triple, receipt_path, runtime_images=()):
    """Locked offline release build, identity proof and receipt."""
    code, out, err = run_command(
        ["cargo", "build", "--locked", "--offline", "--release", "--target", triple],
        cwd=repo,
    )
    if code != 0:
        tail = (err or out).strip().splitlines()[-1:] or ["cargo failed without output"]
        raise BuildOnceError("build-failed", tail[0])
    target_dir = facts["target_dir"]
    binary = target_dir / triple / "release" / ARTIFACT_NAME
    if not binary.is_file():
        raise BuildOnceError("artifact-missing", f"{binary} was not produced")
    code, out, _ = run_command([str(binary), "--version"])
    identity = parse_version_line(out) if code == 0 else None
    if identity is None:
        raise BuildOnceError("identity-mismatch", "binary --version has an unrecognised shape")
    if identity["profile"] != "release" or identity["dirty"]:
        raise BuildOnceError(
            "identity-mismatch",
            f"binary embeds profile={identity['profile']} dirty={identity['dirty']}",
        )
    if identity["revision"] != facts["source_sha"][:12]:
        raise BuildOnceError(
            "identity-mismatch",
            f"binary embeds revision {identity['revision']} but HEAD is "
            f"{facts['source_sha'][:12]}",
        )
    glibc_required = max_glibc_version(binary)
    if glibc_required is None:
        raise BuildOnceError(
            "glibc-undetected",
            "no GLIBC symbol version found in the binary; refusing to guess a floor",
        )
    probes = [runtime_probe(binary, image) for image in runtime_images]
    # The cache marker is written only now: a build whose artifact
    # failed identity or glibc verification must not bless this cache
    # for the current lock.
    write_lock_marker(target_dir, triple, facts["cargo_lock_sha256"])
    receipt = {
        "task": "HDB-279",
        "built_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "source_sha": facts["source_sha"],
        "expect_sha": facts.get("expect_sha"),
        "version": identity["version"],
        "profile": identity["profile"],
        "target": triple,
        "artifact": {
            "path": f"{triple}/release/{ARTIFACT_NAME}",
            "sha256": sha256_file(binary),
            "size_bytes": binary.stat().st_size,
        },
        "rustc_release": facts["rustc_release"],
        "cargo": cargo_version_line(),
        "toolchain_pin": facts["toolchain_pin"],
        "cargo_lock_sha256": facts["cargo_lock_sha256"],
        "glibc_required": glibc_required,
        "glibc_required_basis": (
            "symbol-versions+runtime-probes" if probes else "symbol-versions"
        ),
        "glibc_runtime_probes": probes,
        "glibc_build_env": glibc_build_env(),
        "dirty": False,
    }
    if not SHA256_HEX.match(receipt["artifact"]["sha256"]):
        raise BuildOnceError("identity-mismatch", "artifact hash is not SHA-256 hex")
    receipt_path = Path(receipt_path)
    receipt_path.parent.mkdir(parents=True, exist_ok=True)
    receipt_path.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n")
    return receipt


def default_repo():
    """Repository root derived from this script's location."""
    return Path(__file__).resolve().parent.parent


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo", default=str(default_repo()), help="repository root")
    parser.add_argument("--expect-sha", default=None, help="required source SHA (prefix allowed)")
    parser.add_argument("--target", default=DEFAULT_TARGET, help="rust target triple")
    parser.add_argument(
        "--receipt",
        default=None,
        help="receipt path (default: <repo>/target/hdb279-receipt.json)",
    )
    parser.add_argument(
        "--check-only",
        action="store_true",
        help="run identity preconditions without building",
    )
    parser.add_argument(
        "--glibc-runtime-images",
        default=os.environ.get("HDB279_GLIBC_RUNTIME_IMAGES", ""),
        help="comma-separated container images to probe the built binary in",
    )
    args = parser.parse_args(argv)
    repo = Path(args.repo)
    receipt_path = (
        Path(args.receipt) if args.receipt else repo / "target" / "hdb279-receipt.json"
    )
    try:
        facts = check_preconditions(repo, args.expect_sha, args.target)
    except BuildOnceError as exc:
        print(f"HDB279-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    if args.check_only:
        print(
            "HDB279-PASS check-only "
            f"source_sha={facts['source_sha']} lock={facts['cargo_lock_sha256'][:12]} "
            f"rustc={facts['rustc_release']} pin={facts['toolchain_pin']}"
        )
        return 0
    runtime_images = [
        image.strip() for image in args.glibc_runtime_images.split(",") if image.strip()
    ]
    try:
        receipt = build_and_receipt(
            repo, facts, args.target, receipt_path, runtime_images=runtime_images
        )
    except BuildOnceError as exc:
        print(f"HDB279-FAIL reason={exc.reason} detail={exc.detail}", file=sys.stderr)
        return 1
    print(
        "HDB279-PASS build "
        f"sha={receipt['source_sha'][:12]} version={receipt['version']} "
        f"profile={receipt['profile']} glibc_required={receipt['glibc_required']} "
        f"artifact_sha256={receipt['artifact']['sha256']}"
    )
    print(f"HDB279 receipt written to {receipt_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
