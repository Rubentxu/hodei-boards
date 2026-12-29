#!/usr/bin/env python3
"""Code Mode environment check and bounded receipt runner (HDB-282).

Stdlib only, no network. Probes podman presence, version floor,
rootless mode and image digest against the pin in manifest.json
(same reason codes as the Rust `PodmanExecutor::check_environment`).
An unready environment exits 1 without running any recipe and
without announcing support; recipes only ever run inside the
pinned container with the same hardening flags as the Rust
executor. With `--run-receipt` it executes the bounded synthetic
recipe, verifies the reproducible output, the declared limits
and that no labelled container survives, and writes a receipt.

Usage:
  python3 deploy/code-mode/check.py [--json]
  python3 deploy/code-mode/check.py --run-receipt --receipt PATH
      [--negative-probes]

Exit 0: environment ready (or receipt verdict PASS).
Exit 1: environment not ready or receipt verdict FAIL.
"""

import argparse
import hashlib
import json
import re
import shutil
import subprocess
import sys
import uuid
from pathlib import Path

# Mirror of the Rust prelude in crates/hodei-boards/src/code_mode.rs.
# The receipt output hash in manifest.json pins the combined
# behaviour, so drift here fails the receipt instead of passing silently.
PRELUDE = """import json as _json, sys as _sys
_data = _json.load(_sys.stdin)
_calls = [0]
def tasks():
    _calls[0] += 1
    return _data.get('tasks') or []
def task_count():
    _calls[0] += 1
    return len(_data.get('tasks') or [])
def get_task(task_id):
    _calls[0] += 1
    for _t in (_data.get('tasks') or []):
        if _t.get('id') == task_id:
            return _t
    return None
def public_task(t):
    return {'id': t['id'], 'title': t['title'], 'status': t['status'], 'priority': t.get('priority'), 'readiness': t['readiness']}
def emit(value):
    print(_json.dumps(value, separators=(',', ':')))
"""
EPILOGUE = "\nprint('HDB91_CALLS=' + str(_calls[0]), file=_sys.stderr)\n"
SESSION_LABEL_KEY = "hdb282-session"


def parse_podman_version(text):
    """Parse (major, minor, patch) from `podman version X.Y.Z` output."""
    for token in text.split():
        candidate = token.strip('",')
        if candidate.startswith("v"):
            candidate = candidate[1:]
        match = re.match(r"^(\d+)(?:\.(\d+))?(?:\.(\d+))?", candidate)
        if match and candidate[:1].isdigit():
            return tuple(int(part) if part else 0 for part in match.groups())
    return None


def parse_version_triple(text):
    parts = text.strip().lstrip("v").split(".")
    values = []
    for part in parts[:3]:
        digits = ""
        for char in part:
            if char.isdigit():
                digits += char
            else:
                break
        values.append(int(digits) if digits else 0)
    while len(values) < 3:
        values.append(0)
    return tuple(values)


def pinned_digest(ref):
    """Return the lowercase sha256 hex pin of an image reference, or None."""
    if "@" not in ref:
        return None
    digest = ref.rsplit("@", 1)[1]
    match = re.fullmatch(r"sha256:([0-9a-fA-F]{64})", digest)
    return match.group(1).lower() if match else None


def binary_present(podman):
    if "/" in podman:
        return Path(podman).is_file()
    return shutil.which(podman) is not None


def run_capture(podman, args, input_bytes=None, timeout=15):
    """Run podman capturing output; return (returncode|None, stdout, stderr)."""
    try:
        completed = subprocess.run(
            [podman, *args],
            input=input_bytes,
            capture_output=True,
            timeout=timeout,
            check=False,
        )
        return completed.returncode, completed.stdout, completed.stderr
    except (OSError, subprocess.SubprocessError):
        return None, b"", b""


def inspect_digest_matches(document, pinned_hex):
    if isinstance(document, dict):
        objects = [document]
    elif isinstance(document, list):
        objects = document
    else:
        return False
    for obj in objects:
        if not isinstance(obj, dict):
            continue
        candidates = []
        digests = obj.get("RepoDigests")
        if isinstance(digests, list):
            candidates.extend(d for d in digests if isinstance(d, str))
        digest = obj.get("Digest")
        if isinstance(digest, str):
            candidates.append(digest)
        for candidate in candidates:
            tail = candidate.rsplit("@", 1)[-1]
            hexpart = tail[len("sha256:"):] if tail.startswith("sha256:") else tail
            if hexpart.lower() == pinned_hex:
                return True
    return False


def check_environment(manifest, podman_override=None, image_override=None):
    """Probe the environment; mirror of the Rust check_environment."""
    podman = podman_override or manifest["podman"]["binary"]
    image = image_override or manifest["image"]["reference"]
    minimum = parse_version_triple(manifest["podman"]["minimumVersion"])
    reasons = []
    present = binary_present(podman)
    version = None
    rootless = None
    image_present = False
    image_verified = False
    pinned = pinned_digest(image)
    if not present:
        reasons.append("podman_missing")
    else:
        rc, stdout, _ = run_capture(podman, ["--version"])
        if rc == 0:
            version = parse_podman_version(stdout.decode("utf-8", "replace"))
        if version is None:
            reasons.append("podman_version_unknown")
        elif version < minimum:
            reasons.append("podman_too_old")
        rc, stdout, _ = run_capture(
            podman, ["info", "--format", "{{.Host.Security.Rootless}}"]
        )
        text = stdout.decode("utf-8", "replace").strip() if rc == 0 else ""
        if text == "true":
            rootless = True
        elif text == "false":
            rootless = False
            reasons.append("not_rootless")
        else:
            reasons.append("rootless_unknown")
        rc, _, _ = run_capture(podman, ["image", "exists", image])
        image_present = rc == 0
        if image_present and pinned is not None:
            rc, stdout, _ = run_capture(podman, ["image", "inspect", image])
            if rc == 0:
                try:
                    document = json.loads(stdout.decode("utf-8", "replace"))
                    image_verified = inspect_digest_matches(document, pinned)
                except (ValueError, UnicodeDecodeError):
                    image_verified = False
        if not image_present:
            reasons.append("image_missing")
        elif pinned is None:
            reasons.append("image_unpinned")
        elif not image_verified:
            reasons.append("image_digest_mismatch")
    return {
        "podman": podman,
        "binaryPresent": present,
        "podmanVersion": ".".join(str(p) for p in version) if version else None,
        "minimumPodmanVersion": manifest["podman"]["minimumVersion"],
        "rootless": rootless,
        "image": image,
        "pinnedDigest": f"sha256:{pinned}" if pinned else None,
        "imagePresent": image_present,
        "imageVerified": image_verified,
        "ready": not reasons,
        "reasons": reasons,
    }


def session_container_ids(podman, label):
    rc, stdout, _ = run_capture(
        podman,
        ["ps", "-a", "-q", "--filter", f"label={SESSION_LABEL_KEY}={label}"],
    )
    if rc != 0:
        return []
    text = stdout.decode("utf-8", "replace")
    return [line.strip() for line in text.splitlines() if line.strip()]


def cleanup_session(podman, label):
    ids = session_container_ids(podman, label)
    if not ids:
        return
    run_capture(podman, ["kill", "-s", "KILL", *ids])
    run_capture(podman, ["rm", "-f", *ids])


def parse_call_count(stderr_text):
    count = 0
    for line in reversed(stderr_text.splitlines()):
        stripped = line.strip()
        if stripped.startswith("HDB91_CALLS="):
            try:
                count = int(stripped.split("=", 1)[1].strip())
            except ValueError:
                count = 0
            break
    return count


def run_receipt(manifest_path, manifest, podman, image, report):
    """Run the bounded synthetic recipe in the pinned container."""
    bundle = manifest_path.resolve().parent
    limits = manifest["limits"]
    expected = manifest["synthetic"]["expectedReceipt"]
    recipe_text = (bundle / manifest["synthetic"]["recipe"]).read_text(encoding="utf-8")
    input_bytes = (bundle / manifest["synthetic"]["input"]).read_bytes()
    label = f"hdb282-{uuid.uuid4().hex[:12]}"
    receipt = {
        "schemaVersion": 1,
        "task": manifest.get("task", "HDB-282"),
        "component": manifest.get("component", "code-mode-executor"),
        "environment": report,
        "limits": limits,
        "runPerformed": False,
        "verdict": "FAIL",
    }
    if len(input_bytes) > limits["maxInputBytes"]:
        receipt["failure"] = "input_too_large"
        return receipt
    program = PRELUDE + recipe_text + EPILOGUE
    cpus = f"{limits['cpuMillicores'] / 1000:.2f}"
    args = [
        "run", "--rm", "-i", "--pull=never", "--network=none",
        "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges",
        "--pids-limit=64", "--user=65534:65534",
        "--tmpfs", "/tmp:rw,noexec,nosuid,size=16m",
        "-e", "HOME=/tmp", "-e", "PYTHONDONTWRITEBYTECODE=1",
        "-e", "PYTHONNOUSERSITE=1",
        f"--memory={limits['memoryBytes']}",
        f"--memory-swap={limits['memoryBytes']}",
        f"--cpus={cpus}",
        f"--label={SESSION_LABEL_KEY}={label}",
        image, "python3", "-c", program,
    ]
    timeout = limits["wallSeconds"] + 10
    try:
        completed = subprocess.run(
            [podman, *args],
            input=input_bytes,
            capture_output=True,
            timeout=timeout,
            check=False,
        )
        returncode, stdout, stderr = completed.returncode, completed.stdout, completed.stderr
        timed_out = False
    except subprocess.TimeoutExpired:
        returncode, stdout, stderr, timed_out = None, b"", b"", True
    except OSError:
        returncode, stdout, stderr, timed_out = None, b"", b"", False
    cleanup_session(podman, label)
    # Version probe inside the same pinned image (ephemeral, labelled).
    python_version = None
    rc, vout, _ = run_capture(
        podman,
        ["run", "--rm", "--network=none", "--pull=never",
         f"--label={SESSION_LABEL_KEY}={label}", image, "python3", "--version"],
        timeout=30,
    )
    if rc == 0:
        text = vout.decode("utf-8", "replace").strip()
        match = re.search(r"Python\s+(\d+\.\d+\.\d+)", text)
        python_version = match.group(1) if match else text or None
    cleanup_session(podman, label)
    leftover = session_container_ids(podman, label)
    stderr_text = stderr.decode("utf-8", "replace")
    output_sha = hashlib.sha256(stdout).hexdigest()
    try:
        output_value = json.loads(stdout.decode("utf-8"))
    except (ValueError, UnicodeDecodeError):
        output_value = None
    expected_value = None
    if isinstance(expected.get("output"), str):
        try:
            expected_value = json.loads(expected["output"])
        except ValueError:
            expected_value = None
    receipt.update({
        "runPerformed": True,
        "image": image,
        "pinnedDigest": manifest["image"]["digest"],
        "pythonVersionInImage": python_version,
        "sessionLabel": label,
        "inputBytes": len(input_bytes),
        "outputBytes": len(stdout),
        "outputSha256": output_sha,
        "output": output_value,
        "calls": parse_call_count(stderr_text),
        "exitCode": returncode,
        "cleanup": {
            "leftoverContainers": len(leftover),
            "leftoverIds": leftover,
        },
    })
    checks = {
        "exitSuccess": returncode == 0 and not timed_out,
        "outputWithinLimit": len(stdout) <= limits["maxOutputBytes"],
        "outputSha256Matches": output_sha == expected.get("outputSha256"),
        "outputMatches": output_value == expected_value,
        "callsMatch": receipt["calls"] == expected.get("calls"),
        "pythonVersionMatches": python_version == manifest["image"].get("pythonVersion"),
        "noLeftoverContainers": len(leftover) == 0,
    }
    receipt["checks"] = checks
    if timed_out:
        receipt["failure"] = "wall_time_exceeded"
    elif not checks["exitSuccess"]:
        receipt["failure"] = "execution_failed"
    elif not checks["outputWithinLimit"]:
        receipt["failure"] = "output_too_large"
    receipt["verdict"] = "PASS" if all(checks.values()) else "FAIL"
    return receipt


def negative_probes(manifest):
    """Environment-only probes that must fail closed (no recipe run)."""
    probes = []
    missing = check_environment(
        manifest, podman_override="/nonexistent-hdb282/podman"
    )
    probes.append({
        "probe": "runtime_missing",
        "ready": missing["ready"],
        "reasons": missing["reasons"],
    })
    wrong_ref = (
        f"{manifest['image']['repository']}:{manifest['image']['tag']}"
        f"@sha256:{'0' * 64}"
    )
    wrong = check_environment(manifest, image_override=wrong_ref)
    probes.append({
        "probe": "wrong_digest",
        "ready": wrong["ready"],
        "reasons": wrong["reasons"],
    })
    return probes


def render_plain(report):
    lines = [
        f"podman: {report['podman']} present={str(report['binaryPresent']).lower()}",
        f"podmanVersion: {report['podmanVersion']} "
        f"(minimum {report['minimumPodmanVersion']})",
        f"rootless: {report['rootless']}",
        f"image: {report['image']}",
        f"pinnedDigest: {report['pinnedDigest']}",
        f"imagePresent: {str(report['imagePresent']).lower()} "
        f"imageVerified: {str(report['imageVerified']).lower()}",
        f"ready: {str(report['ready']).lower()}",
    ]
    if report["reasons"]:
        lines.append("reasons: " + ",".join(report["reasons"]))
    lines.append(
        "Code Mode support announced: "
        + ("yes" if report["ready"] else "no (environment not ready)")
    )
    return "\n".join(lines) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--manifest",
        default=str(Path(__file__).resolve().parent / "manifest.json"),
        help="path to manifest.json (default: alongside this script)",
    )
    parser.add_argument("--podman", help="podman binary override (diagnostics)")
    parser.add_argument("--image", help="image reference override (diagnostics)")
    parser.add_argument("--json", action="store_true", help="print JSON")
    parser.add_argument(
        "--run-receipt", action="store_true",
        help="run the bounded synthetic recipe (only when ready) and build a receipt",
    )
    parser.add_argument(
        "--negative-probes", action="store_true",
        help="embed fail-closed probes (requires --run-receipt)",
    )
    parser.add_argument("--receipt", help="write receipt JSON to this path")
    args = parser.parse_args(argv)
    manifest_path = Path(args.manifest)
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        print(f"error: cannot load manifest {manifest_path}: {error}", file=sys.stderr)
        return 1
    report = check_environment(manifest, args.podman, args.image)
    podman = args.podman or manifest["podman"]["binary"]
    image = args.image or manifest["image"]["reference"]
    if args.run_receipt:
        if report["ready"]:
            receipt = run_receipt(manifest_path, manifest, podman, image, report)
        else:
            receipt = {
                "schemaVersion": 1,
                "task": manifest.get("task", "HDB-282"),
                "component": manifest.get("component", "code-mode-executor"),
                "environment": report,
                "limits": manifest["limits"],
                "runPerformed": False,
                "failure": "environment_not_ready",
                "verdict": "FAIL",
            }
        if args.negative_probes:
            probes = negative_probes(manifest)
            receipt["negativeProbes"] = probes
            if any(probe["ready"] for probe in probes):
                receipt["verdict"] = "FAIL"
                receipt["failure"] = "negative_probe_ready"
        if args.receipt:
            Path(args.receipt).write_text(
                json.dumps(receipt, indent=2, sort_keys=True) + "\n", encoding="utf-8"
            )
        if args.json:
            print(json.dumps(receipt, indent=2, sort_keys=True))
        else:
            print(render_plain(report), end="")
            print(f"receipt verdict: {receipt['verdict']}")
            if receipt.get("outputSha256"):
                print(f"outputSha256: {receipt['outputSha256']}")
            print(f"leftoverContainers: {receipt.get('cleanup', {}).get('leftoverContainers')}")
        return 0 if receipt["verdict"] == "PASS" else 1
    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    else:
        print(render_plain(report), end="")
    return 0 if report["ready"] else 1


if __name__ == "__main__":
    sys.exit(main())
