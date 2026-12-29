#!/usr/bin/env python3
"""Lane test for HDB-296 staging publish/verify/GC against a real registry.

Starts an ephemeral ``registry:2`` container plus the Bearer token
server on loopback (``scripts/staging_harness.py``), signs two
synthetic artifacts through the real HDB-291 CLI pair, publishes
them as an immutable candidate, and verifies from the consumer
principal (pull-only token, dead proxy env). Negatives exercised
through the real CLIs: identical retry is a no-op, same version
with a different hash aborts as version-conflict, a deleted
signature blob aborts the consumer, an unknown index digest
aborts, a consumer-token publish is rejected by the registry,
and GC deletes only an orphan blob while the retained candidate
still verifies afterwards.

Run with: python3 scripts/test_publish_staging.py
Exit 0 PASS, 1 FAIL, 2 BLOCKED (podman/registry/cosign unavailable).
"""

import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import staging_harness as harness  # noqa: E402
from staging_client import RegistryClient  # noqa: E402

REPO = Path(__file__).resolve().parent.parent
SCRIPTS = REPO / "scripts"
SIGN = SCRIPTS / "sign_artifacts.py"
PUBLISH = SCRIPTS / "publish_staging.py"
VERIFY = SCRIPTS / "verify_staging.py"
ISSUER = "hodei-boards pipelinek build-once signer"
SOURCE_SHA = "0123456789abcdef0123456789abcdef01234567"
VERSION = "0.1.0-test000001"


def sha256_file(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def dead_proxy_env():
    env = dict(os.environ)
    for key in ("http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"):
        env[key] = "http://127.0.0.1:9"
    env["NO_PROXY"] = "127.0.0.1,localhost"
    env["no_proxy"] = "127.0.0.1,localhost"
    return env


def make_fake_advisory_db(directory):
    db = Path(directory) / "advisory-db"
    (db / "crates" / "fake-crate").mkdir(parents=True)
    (db / "crates" / "fake-crate" / "advisory.md").write_text("synthetic\n")

    def git(*args):
        subprocess.run(["git", "-C", str(db), *args], check=True,
                       stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

    git("init", "-q")
    git("add", "-A")
    git("-c", "user.name=probe", "-c", "user.email=probe@example.invalid",
        "commit", "-qm", "chore: synthetic advisory db")
    return db


class Failure(Exception):
    pass


def check(label, condition, detail=""):
    status = "PASS" if condition else "FAIL"
    print(f"{status} {label} {detail}".strip())
    if not condition:
        raise Failure(label)


def run_cli(cmd, env=None):
    return subprocess.run(cmd, cwd=str(REPO), env=env or dict(os.environ),
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          text=True, timeout=900, check=False)


def make_chart_tgz(path, extra=b""):
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w") as tar:
        for name, content in (
            ("hodei-boards/Chart.yaml",
             b"apiVersion: v2\nname: hodei-boards\nversion: 0.2.0-rc.1\n"),
            ("hodei-boards/values.yaml", b"replicaCount: 1\n" + extra),
        ):
            info = tarfile.TarInfo(name)
            info.size = len(content)
            info.mtime = 0
            tar.addfile(info, io.BytesIO(content))
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    import gzip
    with gzip.GzipFile(filename="", mode="wb", fileobj=open(path, "wb"), mtime=0) as gz:
        gz.write(raw.getvalue())
    return path


def sign_artifact(ctx, artifact, kind, tag):
    out = ctx["work"] / f"signed-{tag}"
    out.mkdir(parents=True, exist_ok=True)
    provenance = out / "provenance.json"
    bundle = out / "provenance.json.bundle.json"
    sbom = out / "sbom.json"
    proc = run_cli([
        sys.executable, str(SIGN),
        "--artifact", str(artifact), "--artifact-kind", kind,
        "--build-receipt", str(ctx["receipt"]),
        "--key", str(ctx["key"]), "--pubkey", str(ctx["pub"]),
        "--pin", str(ctx["pin"]),
        "--provenance-out", str(provenance),
        "--bundle-out", str(bundle), "--sbom-out", str(sbom),
        "--exceptions", str(ctx["exceptions"]),
        "--audit-json", str(ctx["audit"]),
        "--advisory-db", str(ctx["db"]),
    ])
    check(f"sign-{tag}", proc.returncode == 0, (proc.stdout + proc.stderr).strip()[:200])
    return provenance, bundle, sbom


def publish_cmd(ctx, token_file, version, chart, generic):
    return [
        sys.executable, str(PUBLISH), "publish",
        "--staging-url", ctx["stack"].staging_url,
        "--version", version,
        "--token-file", str(token_file),
        "--build-receipt", str(ctx["receipt"]),
        "--artifact", f"helm-chart={chart[0]}:{chart[1]}:{chart[2]}:{chart[3]}",
        "--artifact", f"generic={generic[0]}:{generic[1]}:{generic[2]}:{generic[3]}",
        "--trust-pub", str(ctx["pub"]), "--trust-pin", str(ctx["pin"]),
        "--cosign-key", str(ctx["key"]),
    ]


def verify_cmd(ctx, out_name, version=None, digest=None):
    cmd = [
        sys.executable, str(VERIFY),
        "--staging-url", ctx["stack"].staging_url,
        "--token-file", str(ctx["stack"].token_files["consumer"]),
        "--pubkey", str(ctx["pub"]), "--pin", str(ctx["pin"]),
        "--out-dir", str(ctx["work"] / out_name),
    ]
    if digest:
        cmd += ["--index-manifest-digest", digest]
    else:
        cmd += ["--version", version or VERSION]
    return run_cli(cmd, env=dead_proxy_env())


def main():
    if not shutil.which("podman") or not shutil.which("cosign"):
        print("BLOCKED podman/cosign not available for the staging lane test")
        return 2
    probe = subprocess.run(
        ["podman", "image", "exists", harness.REGISTRY_IMAGE],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False,
    )
    if probe.returncode != 0:
        print(f"BLOCKED {harness.REGISTRY_IMAGE} not in the local podman cache")
        return 2
    work = Path(tempfile.mkdtemp(prefix="hdb296-test-"))
    stack = harness.StagingStack(work / "stack")
    ctx = {"work": work, "stack": stack}
    try:
        stack.start()
        print(f"PASS stack-started url={stack.staging_url} container={stack.container_name}")
        env = dict(os.environ, COSIGN_PASSWORD="")
        keys = work / "keys"
        keys.mkdir()
        proc = subprocess.run(
            ["cosign", "generate-key-pair", "--output-key-prefix", str(keys / "signer")],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            timeout=120, check=False,
        )
        check("cosign-keypair", proc.returncode == 0, proc.stderr.strip()[:160])
        ctx["key"] = keys / "signer.key"
        ctx["pub"] = keys / "signer.pub"
        ctx["pin"] = work / "trust-root.json"
        ctx["pin"].write_text(json.dumps({
            "issuer": ISSUER,
            "public_key_sha256": sha256_file(ctx["pub"]),
            "public_key_file": "security/signing/trust-root.pub",
        }, indent=2, sort_keys=True) + "\n")
        ctx["receipt"] = work / "build-receipt.json"
        ctx["receipt"].write_text(json.dumps({
            "source_sha": SOURCE_SHA, "built_at": "2026-12-29T00:00:00Z",
            "version": "0.1.0", "profile": "release",
            "target": "x86_64-unknown-linux-gnu", "dirty": False,
            "artifact": {"sha256": "f" * 64},
            "cargo_lock_sha256": "e" * 64,
            "rustc_release": "1.99.0", "toolchain_pin": "1.99.0",
        }))
        ctx["db"] = make_fake_advisory_db(work)
        ctx["audit"] = work / "audit-clean.json"
        ctx["audit"].write_text(json.dumps({
            "database": {"advisory-count": 1691},
            "vulnerabilities": {"count": 0, "list": []},
            "warnings": {"unmaintained": [], "unsound": []},
        }))
        ctx["exceptions"] = work / "exceptions.json"
        ctx["exceptions"].write_text(json.dumps({"exceptions": []}))

        chart_path = make_chart_tgz(work / "hodei-boards-0.2.0-rc.1.tgz")
        generic_path = work / "dummy-generic.bin"
        generic_path.write_bytes(b"synthetic generic artifact for HDB-296 tests\n" * 4)
        chart = (chart_path, *sign_artifact(ctx, chart_path, "generic", "chart"))
        generic = (generic_path, *sign_artifact(ctx, generic_path, "generic", "generic"))

        publisher = stack.token_files["publisher"]
        consumer = stack.token_files["consumer"]
        proc = run_cli(publish_cmd(ctx, publisher, VERSION, chart, generic))
        check("publish-positive", proc.returncode == 0 and "HDB296-PASS" in proc.stdout,
              (proc.stdout + proc.stderr).strip()[:250])
        index_digest = None
        for token in proc.stdout.split():
            if token.startswith("index_manifest="):
                index_digest = token.split("=", 1)[1]
        check("publish-index-digest", bool(index_digest), proc.stdout.strip()[:120])

        proc = verify_cmd(ctx, "consumer-1")
        check("consumer-verify-positive", proc.returncode == 0 and "HDB296-VERIFY-PASS" in proc.stdout,
              (proc.stdout + proc.stderr).strip()[:300])

        proc = run_cli(publish_cmd(ctx, publisher, VERSION, chart, generic))
        check("retry-identical-noop", proc.returncode == 0 and "HDB296-NOOP" in proc.stdout
              and f"index_manifest={index_digest}" in proc.stdout,
              (proc.stdout + proc.stderr).strip()[:2000])

        mod_path = make_chart_tgz(work / "mod" / "hodei-boards-0.2.0-rc.1.tgz", extra=b"# changed\n")
        # Same basename inside another dir: provenance keeps the declared name.
        mod_chart = (mod_path, *sign_artifact(ctx, mod_path, "generic", "modchart"))
        proc = run_cli(publish_cmd(ctx, publisher, VERSION, mod_chart, generic))
        check("version-conflict-aborts", proc.returncode == 1 and "version-conflict" in proc.stderr,
              (proc.stdout + proc.stderr).strip()[:250])

        creds = stack.creds["publisher"]
        client = RegistryClient(stack.staging_url, creds["username"], creds["password"])
        bundle_bytes = chart[2].read_bytes()
        bundle_digest = "sha256:" + hashlib.sha256(bundle_bytes).hexdigest()
        check("signature-blob-delete", client.delete_blob("hdb296/meta", bundle_digest))
        proc = verify_cmd(ctx, "consumer-sigloss")
        check("signature-loss-aborts-consumer", proc.returncode == 1 and "signature-missing" in proc.stderr,
              (proc.stdout + proc.stderr).strip()[:250])
        client.upload_blob("hdb296/meta", bundle_bytes)
        proc = verify_cmd(ctx, "consumer-restored")
        check("consumer-verify-after-restore", proc.returncode == 0,
              (proc.stdout + proc.stderr).strip()[:200])

        proc = verify_cmd(ctx, "consumer-ghost", digest="sha256:" + "0" * 64)
        check("unknown-digest-aborts", proc.returncode == 1 and "index-missing" in proc.stderr,
              (proc.stdout + proc.stderr).strip()[:250])

        proc = run_cli(publish_cmd(ctx, consumer, "0.1.0-test000002", chart, generic))
        check("consumer-publish-rejected", proc.returncode == 1 and "unauthorized" in proc.stderr,
              (proc.stdout + proc.stderr).strip()[:250])

        orphan = client.upload_blob("hdb296/meta", b"orphan blob never referenced by any index\n")
        proc = run_cli([
            sys.executable, str(PUBLISH), "gc",
            "--staging-url", stack.staging_url,
            "--token-file", str(publisher),
            "--storage-dir", str(stack.storage_dir),
        ])
        check("gc-deletes-orphan", proc.returncode == 0 and "deleted=1" in proc.stdout,
              (proc.stdout + proc.stderr).strip()[:250])
        check("orphan-blob-gone", not client.blob_exists("hdb296/meta", orphan))
        proc = verify_cmd(ctx, "consumer-after-gc")
        check("retained-candidate-survives-gc", proc.returncode == 0 and "HDB296-VERIFY-PASS" in proc.stdout,
              (proc.stdout + proc.stderr).strip()[:250])
        print("HDB296-LANE-PASS publish/verify/retry/conflict/signature-loss/unknown-digest/forbidden/gc")
        return 0
    except Failure:
        return 1
    finally:
        stack.stop()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
