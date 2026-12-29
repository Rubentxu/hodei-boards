#!/usr/bin/env python3
"""Lane test for HDB-300 channel promotion over a real staging registry.

Starts an ephemeral ``registry:2`` plus the HDB-296 token server on
loopback, publishes four synthetic candidates through the real
HDB-291 signing + HDB-296 publish lanes (previous stable ``0.1.0``,
final ``0.2.0``, prerelease ``0.3.0-rc.1`` and its final successor
``0.3.0`` with different bytes), then exercises the real channel
CLI: init, set-rc, promotion rc->stable on the identical digest,
revocation back to the previous stable pointer, and the negatives
(untested digest, promotion without a registered approval,
promotion without a usable signing key, prerelease rename,
publisher credential on the consumer lane, tampered channel
signature). A closing HDB-303 section exercises the platform
guard (AC2): an experimental linux/arm64 candidate enters rc but
its promotion to stable aborts, while the same platform marked
supported with a registered native test promotes and verifies.
Every positive consumer check runs the pull-only
verify_channel.py in a fresh process under a dead proxy.

Run with: python3 scripts/test_promote_channel.py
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
from publish_staging import manifest_bytes  # noqa: E402
from staging_client import RegistryClient, digest_of  # noqa: E402

REPO = Path(__file__).resolve().parent.parent
SCRIPTS = REPO / "scripts"
SIGN = SCRIPTS / "sign_artifacts.py"
PUBLISH = SCRIPTS / "publish_staging.py"
PROMOTE = SCRIPTS / "promote_channel.py"
VERIFY_CH = SCRIPTS / "verify_channel.py"
ISSUER = "hodei-boards pipelinek build-once signer"
CHANNEL_ISSUER = "hodei-boards channel promotion signer (HDB-300 exercise)"
SOURCE_SHA = "0123456789abcdef0123456789abcdef01234567"
VERSIONS = ("0.1.0", "0.2.0", "0.3.0-rc.1", "0.3.0")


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


def field(text, name):
    for token in (text or "").split():
        if token.startswith(name + "="):
            return token.split("=", 1)[1]
    return None


def make_chart_tgz(path, version):
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w") as tar:
        for name, content in (
            ("hodei-boards/Chart.yaml",
             f"apiVersion: v2\nname: hodei-boards\nversion: {version}\n".encode()),
            ("hodei-boards/values.yaml", f"release: {version}\n".encode()),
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


def sign_artifact(ctx, artifact, tag):
    out = ctx["work"] / f"signed-{tag}"
    out.mkdir(parents=True, exist_ok=True)
    provenance = out / "provenance.json"
    bundle = out / "provenance.json.bundle.json"
    sbom = out / "sbom.json"
    proc = run_cli([
        sys.executable, str(SIGN),
        "--artifact", str(artifact), "--artifact-kind", "generic",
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


def publish_candidate(ctx, version, publish_extra=()):
    safe = version.replace("-", "_")
    chart_path = make_chart_tgz(ctx["work"] / f"chart-{safe}.tgz", version)
    generic_path = ctx["work"] / f"generic-{safe}.bin"
    generic_path.write_bytes(f"synthetic generic artifact HDB-300 {version}\n".encode() * 4)
    chart = (chart_path, *sign_artifact(ctx, chart_path, f"chart-{safe}"))
    generic = (generic_path, *sign_artifact(ctx, generic_path, f"generic-{safe}"))
    proc = run_cli([
        sys.executable, str(PUBLISH), "publish",
        "--staging-url", ctx["stack"].staging_url,
        "--version", version,
        "--token-file", str(ctx["stack"].token_files["publisher"]),
        "--build-receipt", str(ctx["receipt"]),
        "--artifact", f"helm-chart={chart[0]}:{chart[1]}:{chart[2]}:{chart[3]}",
        "--artifact", f"generic={generic[0]}:{generic[1]}:{generic[2]}:{generic[3]}",
        "--trust-pub", str(ctx["pub"]), "--trust-pin", str(ctx["pin"]),
        "--cosign-key", str(ctx["key"]),
        *publish_extra,
    ])
    check(f"publish-{safe}", proc.returncode == 0 and "HDB296-PASS" in proc.stdout,
          (proc.stdout + proc.stderr).strip()[:250])
    digest = field(proc.stdout, "index_manifest")
    check(f"publish-digest-{safe}", bool(digest), proc.stdout.strip()[:160])
    return digest


def approval_file(ctx, name, action, version, digest, minute,
                  approver="release-manager@example.invalid"):
    path = ctx["work"] / f"approval-{name}.json"
    path.write_text(json.dumps({
        "approver": approver,
        "approved_at": f"2026-12-29T10:{minute:02d}:00Z",
        "action": action,
        "version": version,
        "index_manifest_digest": digest,
    }, indent=2, sort_keys=True) + "\n")
    return path


def notes_file(ctx, name, text):
    path = ctx["work"] / f"notes-{name}.txt"
    path.write_text(text + "\n")
    return path


def channel_cmd(ctx, mode, approval, notes, minute, version=None, digest=None,
                reason=None, cosign_key=None):
    cmd = [
        sys.executable, str(PROMOTE), mode,
        "--staging-url", ctx["stack"].staging_url,
        "--token-file", str(ctx["stack"].token_files["publisher"]),
        "--channel-pub", str(ctx["channel_pub"]),
        "--channel-pin", str(ctx["channel_pin"]),
        "--cosign-key", str(cosign_key or ctx["channel_key"]),
        "--approval-file", str(approval),
        "--release-notes-file", str(notes),
        "--at", f"2026-12-29T10:{minute:02d}:30Z",
    ]
    if version:
        cmd += ["--version", version, "--index-manifest-digest", digest]
    if reason:
        cmd += ["--reason", reason]
    return run_cli(cmd)


def verify_channel(ctx, out_name, channel="stable", version=None, digest=None,
                   tag=None, token=None):
    cmd = [
        sys.executable, str(VERIFY_CH),
        "--staging-url", ctx["stack"].staging_url,
        "--token-file", str(token or ctx["stack"].token_files["consumer"]),
        "--channel-pub", str(ctx["channel_pub"]),
        "--channel-pin", str(ctx["channel_pin"]),
        "--staging-pub", str(ctx["pub"]), "--staging-pin", str(ctx["pin"]),
        "--out-dir", str(ctx["work"] / out_name),
        "--channel", channel,
    ]
    if version:
        cmd += ["--expected-version", version]
    if digest:
        cmd += ["--expected-digest", digest]
    if tag:
        cmd += ["--channel-tag", tag]
    return run_cli(cmd, env=dead_proxy_env())


def gen_keypair(ctx, stem, pin_name, issuer):
    keys = ctx["work"] / "keys"
    keys.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, COSIGN_PASSWORD="")
    proc = subprocess.run(
        ["cosign", "generate-key-pair", "--output-key-prefix", str(keys / stem)],
        env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        timeout=120, check=False,
    )
    check(f"cosign-keypair-{stem}", proc.returncode == 0, proc.stderr.strip()[:160])
    pin = ctx["work"] / pin_name
    pin.write_text(json.dumps({
        "issuer": issuer,
        "public_key_sha256": sha256_file(keys / f"{stem}.pub"),
        "public_key_file": f"exercise-{stem}.pub (outside repo; HDB-300 only)",
    }, indent=2, sort_keys=True) + "\n")
    return keys / f"{stem}.key", keys / f"{stem}.pub", pin


def main():
    if not shutil.which("podman") or not shutil.which("cosign"):
        print("BLOCKED podman/cosign not available for the channel lane test")
        return 2
    probe = subprocess.run(
        ["podman", "image", "exists", harness.REGISTRY_IMAGE],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False,
    )
    if probe.returncode != 0:
        print(f"BLOCKED {harness.REGISTRY_IMAGE} not in the local podman cache")
        return 2
    work = Path(tempfile.mkdtemp(prefix="hdb300-test-"))
    stack = harness.StagingStack(work / "stack")
    ctx = {"work": work, "stack": stack}
    try:
        stack.start()
        print(f"PASS stack-started url={stack.staging_url} container={stack.container_name}")
        ctx["key"], ctx["pub"], ctx["pin"] = gen_keypair(ctx, "signer", "trust-root.json", ISSUER)
        ctx["channel_key"], ctx["channel_pub"], ctx["channel_pin"] = gen_keypair(
            ctx, "channel-signer", "channel-trust-root.json", CHANNEL_ISSUER)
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

        digests = {v: publish_candidate(ctx, v) for v in VERSIONS}
        check("candidate-digests-distinct", len(set(digests.values())) == len(VERSIONS),
              ",".join(f"{v}={d[:19]}" for v, d in digests.items()))
        prev, final02, pre03, final03 = (digests[v] for v in VERSIONS)

        # seq 1: init with previous stable 0.1.0.
        proc = channel_cmd(
            ctx, "init",
            approval_file(ctx, "init", "init", "0.1.0", prev, 1),
            notes_file(ctx, "init", "Baseline previous stable 0.1.0 for HDB-300."), 1,
            version="0.1.0", digest=prev)
        check("init", proc.returncode == 0 and field(proc.stdout, "seq") == "1",
              (proc.stdout + proc.stderr).strip()[:250])
        proc = verify_channel(ctx, "consumer-init", version="0.1.0", digest=prev)
        check("consumer-after-init", proc.returncode == 0 and "HDB300-VERIFY-PASS" in proc.stdout,
              (proc.stdout + proc.stderr).strip()[:300])

        # Negative: pointer to a digest never published/tested.
        ghost = "sha256:" + "0" * 64
        proc = channel_cmd(
            ctx, "set-rc",
            approval_file(ctx, "ghost", "set-rc", "0.2.0", ghost, 2),
            notes_file(ctx, "ghost", "Ghost candidate must be rejected."), 2,
            version="0.2.0", digest=ghost)
        check("untested-digest-aborts", proc.returncode == 1 and "candidate-not-tested" in proc.stderr,
              (proc.stdout + proc.stderr).strip()[:250])

        # seq 2: rc <- 0.2.0 (final version candidate, new bytes).
        proc = channel_cmd(
            ctx, "set-rc",
            approval_file(ctx, "rc02", "set-rc", "0.2.0", final02, 3),
            notes_file(ctx, "rc02", "Candidate 0.2.0 enters rc after staging tests."), 3,
            version="0.2.0", digest=final02)
        check("set-rc-0.2.0", proc.returncode == 0 and field(proc.stdout, "seq") == "2",
              (proc.stdout + proc.stderr).strip()[:250])

        # Negatives: promotion without registered approval / without signature.
        proc = channel_cmd(
            ctx, "promote",
            approval_file(ctx, "noapproval", "promote", "0.2.0", final02, 4, approver=""),
            notes_file(ctx, "noapproval", "Promotion attempt without approver."), 4)
        check("promote-without-approval-aborts",
              proc.returncode == 1 and "approval-missing" in proc.stderr,
              (proc.stdout + proc.stderr).strip()[:250])
        proc = channel_cmd(
            ctx, "promote",
            approval_file(ctx, "prom02", "promote", "0.2.0", final02, 5),
            notes_file(ctx, "prom02", "Promote 0.2.0 to stable."), 5,
            cosign_key=work / "keys" / "absent.key")
        check("promote-without-signature-aborts",
              proc.returncode == 1 and "signer-key-missing" in proc.stderr,
              (proc.stdout + proc.stderr).strip()[:250])
        proc = verify_channel(ctx, "consumer-after-negatives", version="0.1.0", digest=prev)
        check("stable-unchanged-after-aborts",
              proc.returncode == 0 and field(proc.stdout, "channel_seq") == "2",
              (proc.stdout + proc.stderr).strip()[:300])

        # seq 3: promote rc -> stable; digest must be identical to rc/published.
        proc = channel_cmd(
            ctx, "promote",
            approval_file(ctx, "prom02-ok", "promote", "0.2.0", final02, 6),
            notes_file(ctx, "prom02-ok",
                       "Hodei Boards 0.2.0 promoted from rc: tested bytes unchanged."), 6)
        check("promote-0.2.0",
              proc.returncode == 0 and field(proc.stdout, "seq") == "3"
              and field(proc.stdout, "stable_digest") == final02
              and field(proc.stdout, "rc_digest") == final02,
              (proc.stdout + proc.stderr).strip()[:300])
        proc_stable = verify_channel(ctx, "consumer-prom02", version="0.2.0", digest=final02)
        check("consumer-stable-0.2.0", proc_stable.returncode == 0,
              (proc_stable.stdout + proc_stable.stderr).strip()[:350])
        proc_rc = verify_channel(ctx, "consumer-rc02", channel="rc", version="0.2.0", digest=final02)
        check("consumer-rc-equals-stable-bytes",
              proc_rc.returncode == 0
              and field(proc_rc.stdout, "index_manifest") == field(proc_stable.stdout, "index_manifest"),
              (proc_rc.stdout + proc_rc.stderr).strip()[:250])

        # seq 4: rc <- prerelease; promotion of the same bytes must abort.
        proc = channel_cmd(
            ctx, "set-rc",
            approval_file(ctx, "rcpre", "set-rc", "0.3.0-rc.1", pre03, 7),
            notes_file(ctx, "rcpre", "Prerelease candidate 0.3.0-rc.1 enters rc."), 7,
            version="0.3.0-rc.1", digest=pre03)
        check("set-rc-prerelease", proc.returncode == 0 and field(proc.stdout, "seq") == "4",
              (proc.stdout + proc.stderr).strip()[:250])
        proc = channel_cmd(
            ctx, "promote",
            approval_file(ctx, "prompre", "promote", "0.3.0-rc.1", pre03, 8),
            notes_file(ctx, "prompre", "Must abort: prerelease rename."), 8)
        check("prerelease-promote-aborts",
              proc.returncode == 1 and "prerelease-rename-forbidden" in proc.stderr,
              (proc.stdout + proc.stderr).strip()[:300])
        proc = verify_channel(ctx, "consumer-after-pre-abort", version="0.2.0", digest=final02)
        check("stable-still-0.2.0-after-prerelease-abort",
              proc.returncode == 0 and field(proc.stdout, "channel_seq") == "4",
              (proc.stdout + proc.stderr).strip()[:300])

        # seq 5/6: final successor (new bytes, new digest) promoted.
        check("final03-is-new-bytes", final03 != pre03, f"pre={pre03[:19]} final={final03[:19]}")
        proc = channel_cmd(
            ctx, "set-rc",
            approval_file(ctx, "rc03", "set-rc", "0.3.0", final03, 9),
            notes_file(ctx, "rc03", "Final candidate 0.3.0 (new bytes) enters rc."), 9,
            version="0.3.0", digest=final03)
        check("set-rc-0.3.0", proc.returncode == 0 and field(proc.stdout, "seq") == "5",
              (proc.stdout + proc.stderr).strip()[:250])
        proc = channel_cmd(
            ctx, "promote",
            approval_file(ctx, "prom03", "promote", "0.3.0", final03, 10),
            notes_file(ctx, "prom03", "Hodei Boards 0.3.0 promoted from rc."), 10)
        check("promote-0.3.0",
              proc.returncode == 0 and field(proc.stdout, "seq") == "6"
              and field(proc.stdout, "stable_digest") == final03,
              (proc.stdout + proc.stderr).strip()[:300])
        proc = verify_channel(ctx, "consumer-prom03", version="0.3.0", digest=final03)
        check("consumer-stable-0.3.0", proc.returncode == 0,
              (proc.stdout + proc.stderr).strip()[:350])

        # seq 7: revoke the 0.3.0 promotion; previous stable (0.2.0) restored.
        proc = channel_cmd(
            ctx, "revoke",
            approval_file(ctx, "revoke03", "revoke", "0.2.0", final02, 11),
            notes_file(ctx, "revoke03", "Revocation exercise: restore previous stable."), 11,
            reason="exercise revocation: restore previous stable pointer")
        check("revoke-0.3.0",
              proc.returncode == 0 and field(proc.stdout, "seq") == "7"
              and field(proc.stdout, "stable") == "0.2.0"
              and field(proc.stdout, "stable_digest") == final02,
              (proc.stdout + proc.stderr).strip()[:300])
        proc = verify_channel(ctx, "consumer-after-revoke", version="0.2.0", digest=final02)
        check("consumer-sees-restored-stable",
              proc.returncode == 0 and field(proc.stdout, "movement") == "revoke",
              (proc.stdout + proc.stderr).strip()[:350])

        # --- HDB-303 platform guard: experimental never reaches stable ---
        # seq 8: linux/arm64 experimental candidate may enter rc...
        digest_exp = publish_candidate(
            ctx, "0.4.0", publish_extra=["--platform-id", "linux/arm64"])
        proc = channel_cmd(
            ctx, "set-rc",
            approval_file(ctx, "rc04exp", "set-rc", "0.4.0", digest_exp, 12),
            notes_file(ctx, "rc04exp", "Experimental arm64 candidate enters rc."), 12,
            version="0.4.0", digest=digest_exp)
        check("set-rc-arm64-experimental", proc.returncode == 0
              and field(proc.stdout, "seq") == "8",
              (proc.stdout + proc.stderr).strip()[:250])
        # ...but promotion to stable must abort before any tag moves.
        proc = channel_cmd(
            ctx, "promote",
            approval_file(ctx, "prom04exp", "promote", "0.4.0", digest_exp, 13),
            notes_file(ctx, "prom04exp", "Must abort: experimental platform."), 13)
        check("promote-arm64-experimental-aborts",
              proc.returncode == 1
              and "experimental-platform-stable-forbidden" in proc.stderr,
              (proc.stdout + proc.stderr).strip()[:300])
        proc = verify_channel(ctx, "consumer-after-arm64-abort",
                              version="0.2.0", digest=final02)
        check("stable-still-0.2.0-after-arm64-abort",
              proc.returncode == 0 and field(proc.stdout, "channel_seq") == "8",
              (proc.stdout + proc.stderr).strip()[:300])

        # seq 9/10: same platform, now supported with a registered native
        # test in a temporary policy copy -> promotion passes the guard.
        policy = json.loads(
            (REPO / "packaging/platforms.json").read_text(encoding="utf-8"))
        for entry in policy["platforms"]:
            if entry["id"] == "linux/arm64":
                entry["status"] = "supported"
                entry["nativeTest"] = {
                    "result": "PASS",
                    "evidence": "compat/evidence/hdb-303/receipt.json",
                }
        supported_policy = work / "platforms-supported.json"
        supported_policy.write_text(json.dumps(policy, indent=2, sort_keys=True) + "\n")
        digest_sup = publish_candidate(
            ctx, "0.5.0",
            publish_extra=["--platform-id", "linux/arm64",
                           "--platforms-file", str(supported_policy)])
        proc = channel_cmd(
            ctx, "set-rc",
            approval_file(ctx, "rc05sup", "set-rc", "0.5.0", digest_sup, 14),
            notes_file(ctx, "rc05sup", "Supported arm64 candidate (native PASS) enters rc."), 14,
            version="0.5.0", digest=digest_sup)
        check("set-rc-arm64-supported", proc.returncode == 0
              and field(proc.stdout, "seq") == "9",
              (proc.stdout + proc.stderr).strip()[:250])
        proc = channel_cmd(
            ctx, "promote",
            approval_file(ctx, "prom05sup", "promote", "0.5.0", digest_sup, 15),
            notes_file(ctx, "prom05sup", "Promote supported arm64 0.5.0 to stable."), 15)
        check("promote-arm64-supported-passes-guard",
              proc.returncode == 0 and field(proc.stdout, "seq") == "10"
              and field(proc.stdout, "stable_digest") == digest_sup,
              (proc.stdout + proc.stderr).strip()[:300])
        proc = verify_channel(ctx, "consumer-stable-0.5.0",
                              version="0.5.0", digest=digest_sup)
        check("consumer-stable-arm64-supported",
              proc.returncode == 0
              and field(proc.stdout, "platform_guard") == "platforms-supported",
              (proc.stdout + proc.stderr).strip()[:350])

        # Consumer lane refuses the publisher credential outright.
        proc = verify_channel(ctx, "consumer-pubcred",
                              token=stack.token_files["publisher"])
        check("publisher-credential-refused",
              proc.returncode == 1 and "publisher-credential" in proc.stderr,
              (proc.stdout + proc.stderr).strip()[:250])

        # Tampered channel signature: same document, altered bundle, new tag.
        creds = stack.creds["publisher"]
        client = RegistryClient(stack.staging_url, creds["username"], creds["password"])
        body, _digest, _mt = client.get_manifest("hdb296/channel", "current")
        layers = json.loads(body.decode())["layers"]
        doc_bytes = client.download_blob("hdb296/channel", layers[0]["digest"])
        bundle = bytearray(client.download_blob("hdb296/channel", layers[1]["digest"]))
        bundle[len(bundle) // 2] ^= 0x01
        tampered_digest = client.upload_blob("hdb296/channel", bytes(bundle))
        tampered_body = manifest_bytes(
            "application/vnd.hdb300.channel.v1", "application/json",
            layers[0]["digest"], len(doc_bytes),
            extra_layers=[{"mediaType": "application/json",
                           "digest": tampered_digest, "size": len(bundle)}])
        client.put_manifest("hdb296/channel", "tampered", tampered_body,
                            "application/vnd.oci.image.manifest.v1+json")
        proc = verify_channel(ctx, "consumer-tampered", tag="tampered")
        check("tampered-signature-rejected-by-consumer",
              proc.returncode == 1 and "channel-signature-invalid" in proc.stderr,
              (proc.stdout + proc.stderr).strip()[:300])
        proc = verify_channel(ctx, "consumer-final", version="0.5.0", digest=digest_sup)
        check("stable-untouched-by-tamper-tag", proc.returncode == 0,
              (proc.stdout + proc.stderr).strip()[:250])
        print("HDB300-LANE-PASS init/set-rc/promote/prerelease-abort/final/revoke/tampered/negatives/platform-guard")
        return 0
    except Failure:
        return 1
    finally:
        stack.stop()
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
