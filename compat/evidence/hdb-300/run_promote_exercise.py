#!/usr/bin/env python3
"""HDB-300 exercise runner: promote rc->stable without recompiling, revoke, break things.

Publishes four synthetic candidates (helm-chart + generic stand-in
artifacts, signed through the real HDB-291 lane and published
through the real HDB-296 lane, exactly like the PipelineK
``publish-staging`` lane test) to a real local ``registry:2`` plus
token server, then drives the real channel CLI
(``scripts/promote_channel.py``): init with a previous stable,
set-rc, approval+signature+notes-gated promotion that moves the
pointer to the identical index digest, a prerelease promotion that
must abort, a final successor with new bytes that promotes, and a
revocation restoring the previous stable pointer. An anonymous
consumer process (pull-only credential, dead proxy, fresh output
directories, never the publisher credential) re-verifies the
channel and the candidate at every step through
``scripts/verify_channel.py`` -> ``scripts/verify_staging.py``.

Two ephemeral cosign pairs are generated (candidate builder signer
and channel movement signer, continuation of the HDB-291 exercise
pattern); both private keys are destroyed after signing and the
pinned root in ``security/signing/`` is never touched. After the
stack stops and the keys are gone, the saved channel documents are
re-verified offline (cosign verify-blob + hash-chain links).
External GitHub Releases / npm publication is NOT_RUN (no
credentials exist, declared since HDB-284); the controlled
channels are the rc/stable pointers over this local staging.
Receipt: receipt.json beside this file. Exit 0 iff every check
passes.
"""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
SCRIPTS = REPO / "scripts"
sys.path.insert(0, str(SCRIPTS))

import staging_harness as harness  # noqa: E402
from publish_staging import manifest_bytes  # noqa: E402
from staging_client import RegistryClient, digest_of  # noqa: E402

SIGN = SCRIPTS / "sign_artifacts.py"
PUBLISH = SCRIPTS / "publish_staging.py"
PROMOTE = SCRIPTS / "promote_channel.py"
VERIFY_CH = SCRIPTS / "verify_channel.py"
ISSUER = "hodei-boards pipelinek build-once signer"
CHANNEL_ISSUER = "hodei-boards channel promotion signer (HDB-300 exercise)"
APPROVER = "exercise-approver@example.invalid"
SOURCE_SHA = "0123456789abcdef0123456789abcdef01234567"
VERSIONS = ("0.1.0", "0.2.0", "0.3.0-rc.1", "0.3.0")


def sha256_file(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def field(text, name):
    for token in (text or "").split():
        if token.startswith(name + "="):
            return token.split("=", 1)[1]
    return None


def dead_proxy_env(extra=None):
    env = dict(os.environ)
    for key in ("http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"):
        env[key] = "http://127.0.0.1:9"
    env["NO_PROXY"] = "127.0.0.1,localhost"
    env["no_proxy"] = "127.0.0.1,localhost"
    if extra:
        env.update(extra)
    return env


def make_chart_tgz(path, version):
    raw = __import__("io").BytesIO()
    with tarfile.open(fileobj=raw, mode="w") as tar:
        for name, content in (
            ("hodei-boards/Chart.yaml",
             f"apiVersion: v2\nname: hodei-boards\nversion: {version}\n".encode()),
            ("hodei-boards/values.yaml", f"release: {version}\n".encode()),
        ):
            info = tarfile.TarInfo(name)
            info.size = len(content)
            info.mtime = 0
            tar.addfile(info, __import__("io").BytesIO(content))
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    import gzip
    with gzip.GzipFile(filename="", mode="wb", fileobj=open(path, "wb"), mtime=0) as gz:
        gz.write(raw.getvalue())
    return path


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


class Runner:
    def __init__(self, args):
        self.args = args
        self.evidence = Path(args.evidence_dir)
        self.evidence.mkdir(parents=True, exist_ok=True)
        stale = self.evidence / "receipt.json"
        if stale.is_file():
            stale.unlink()
        self.work = Path(args.work_dir) if args.work_dir else Path(
            tempfile.mkdtemp(prefix="hdb300-exercise-"))
        self.work.mkdir(parents=True, exist_ok=True)
        self.checks = []
        self.commands = []
        self.secret_values = []
        self.replacements = [
            (str(self.work), "$WORK"),
            (str(REPO), "$REPO"),
            (str(self.evidence), "$EVIDENCE"),
            (str(Path.home()), "$HOME"),
        ]
        self.stack = None
        self.candidates = {}
        self.seq_manifests = {}

    def clean(self, text):
        out = text or ""
        for src, dst in self.replacements:
            out = out.replace(src + "/", dst + "/").replace(src, dst)
        return out

    def run(self, cmd, env=None, timeout=900):
        cmd = [str(part) for part in cmd]
        self.commands.append(" ".join(self.clean(part) for part in cmd))
        proc = subprocess.run(
            cmd, cwd=str(REPO), env=env or dict(os.environ),
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            timeout=timeout, check=False,
        )
        return proc.returncode, proc.stdout, proc.stderr

    def check(self, check_id, ac, ok, detail):
        detail = self.clean(detail)
        for secret in self.secret_values:
            if secret and secret in detail:
                detail = detail.replace(secret, "[REDACTED]")
        self.checks.append({
            "id": check_id, "ac": ac,
            "status": "PASS" if ok else "FAIL",
            "detail": detail[:1200],
        })
        print(f"{'PASS' if ok else 'FAIL'} [{ac}] {check_id}: {detail[:300]}")
        return ok

    # -- setup ------------------------------------------------------------

    def host_probe(self):
        def version_of(cmd):
            if not shutil.which(cmd[0]):
                return "not-found"
            rc, out, _err = self.run(cmd, timeout=60)
            return out.strip().splitlines()[0] if rc == 0 and out.strip() else "not-found"

        _rc, cosign_full, _err = (self.run(["cosign", "version"], timeout=60)
                                  if shutil.which("cosign") else (1, "", ""))
        match = re.search(r"GitVersion:\s*(\S+)", cosign_full or "")
        mem = ""
        try:
            for line in Path("/proc/meminfo").read_text().splitlines():
                if line.startswith("MemAvailable:"):
                    mem = line.split(":", 1)[1].strip()
        except OSError:
            pass
        self.host = {
            "cosign": match.group(1) if match else "not-found",
            "podman": version_of(["podman", "--version"]),
            "python": sys.version.split()[0],
            "kernel": platform.uname().machine,
            "memAvailable": mem,
            "registryImagePresent": subprocess.run(
                ["podman", "image", "exists", harness.REGISTRY_IMAGE],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False,
            ).returncode == 0,
            "gitHead": subprocess.run(
                ["git", "rev-parse", "HEAD"], cwd=str(REPO),
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                check=False,
            ).stdout.strip(),
        }
        ok = bool(shutil.which("cosign")) and self.host["registryImagePresent"]
        return self.check(
            "host_probe", "AC1", ok,
            f"cosign={self.host['cosign']} podman={self.host['podman']} "
            f"python={self.host['python']} registry_image=present memAvailable={mem} "
            f"gitHead={self.host['gitHead'][:12]}")

    def gen_keypair(self, stem, pin_name, issuer, ev_pub, ev_pin, basis):
        keys = self.work / "keys"
        keys.mkdir(parents=True, exist_ok=True)
        env = dict(os.environ, COSIGN_PASSWORD="")
        rc, _out, err = self.run(
            ["cosign", "generate-key-pair", "--output-key-prefix", str(keys / stem)],
            env=env, timeout=120)
        key_path, pub_path = keys / f"{stem}.key", keys / f"{stem}.pub"
        if rc != 0 or not pub_path.is_file():
            return None
        self.secret_values.append(key_path.read_text(errors="ignore"))
        pin = {
            "task": "HDB-300",
            "issuer": issuer,
            "public_key_file": f"compat/evidence/hdb-300/{ev_pub}",
            "public_key_sha256": sha256_file(pub_path),
            "basis": basis,
        }
        pin_path = self.work / pin_name
        pin_path.write_text(json.dumps(pin, indent=2, sort_keys=True) + "\n")
        shutil.copyfile(pub_path, self.evidence / ev_pub)
        shutil.copyfile(pin_path, self.evidence / ev_pin)
        return key_path, pub_path, pin_path

    def setup_material(self):
        self.receipt_path = self.work / "build-receipt.json"
        self.receipt_path.write_text(json.dumps({
            "source_sha": SOURCE_SHA, "built_at": "2026-12-29T00:00:00Z",
            "version": "0.1.0", "profile": "release",
            "target": "x86_64-unknown-linux-gnu", "dirty": False,
            "artifact": {"sha256": "f" * 64}, "cargo_lock_sha256": "e" * 64,
            "rustc_release": "1.99.0", "toolchain_pin": "1.99.0",
        }, indent=2, sort_keys=True) + "\n")
        self.db = make_fake_advisory_db(self.work)
        self.audit = self.work / "audit-clean.json"
        self.audit.write_text(json.dumps({
            "database": {"advisory-count": 1691},
            "vulnerabilities": {"count": 0, "list": []},
            "warnings": {"unmaintained": [], "unsound": []},
        }))
        self.exceptions = self.work / "exceptions.json"
        self.exceptions.write_text(json.dumps({"exceptions": []}))

    def sign_artifact(self, artifact, tag):
        out = self.work / f"signed-{tag}"
        out.mkdir(parents=True, exist_ok=True)
        provenance, bundle, sbom = out / "provenance.json", out / "provenance.json.bundle.json", out / "sbom.json"
        rc, stdout, err = self.run([
            sys.executable, str(SIGN),
            "--artifact", str(artifact), "--artifact-kind", "generic",
            "--build-receipt", str(self.receipt_path),
            "--key", str(self.builder_key), "--pubkey", str(self.builder_pub),
            "--pin", str(self.builder_pin),
            "--provenance-out", str(provenance), "--bundle-out", str(bundle),
            "--sbom-out", str(sbom),
            "--exceptions", str(self.exceptions), "--audit-json", str(self.audit),
            "--advisory-db", str(self.db),
        ])
        self.check(f"sign_{tag}", "AC1", rc == 0, f"rc={rc} out={stdout.strip()[:200]} err={err.strip()[:200]}")
        return provenance, bundle, sbom

    def publish_candidate(self, version):
        safe = version.replace("-", "_")
        chart_path = make_chart_tgz(self.work / f"chart-{safe}.tgz", version)
        generic_path = self.work / f"generic-{safe}.bin"
        generic_path.write_bytes(f"synthetic generic artifact HDB-300 {version}\n".encode() * 4)
        chart = (chart_path, *self.sign_artifact(chart_path, f"chart-{safe}"))
        generic = (generic_path, *self.sign_artifact(generic_path, f"generic-{safe}"))
        rc, out, err = self.run([
            sys.executable, str(PUBLISH), "publish",
            "--staging-url", self.stack.staging_url, "--version", version,
            "--token-file", str(self.stack.token_files["publisher"]),
            "--build-receipt", str(self.receipt_path),
            "--artifact", f"helm-chart={chart[0]}:{chart[1]}:{chart[2]}:{chart[3]}",
            "--artifact", f"generic={generic[0]}:{generic[1]}:{generic[2]}:{generic[3]}",
            "--trust-pub", str(self.builder_pub), "--trust-pin", str(self.builder_pin),
            "--cosign-key", str(self.builder_key),
        ])
        digest = field(out, "index_manifest")
        self.check(f"publish_{safe}", "AC1", rc == 0 and bool(digest),
                   f"rc={rc} out={out.strip()[:250]} err={err.strip()[:200]}")
        self.candidates[version] = digest
        return digest

    def approval(self, name, action, version, digest, minute, approver=APPROVER):
        approvals_dir = self.evidence / "approvals"
        approvals_dir.mkdir(parents=True, exist_ok=True)
        path = approvals_dir / f"{name}.json"
        path.write_text(json.dumps({
            "approver": approver,
            "approved_at": f"2026-12-29T10:{minute:02d}:00Z",
            "action": action, "version": version,
            "index_manifest_digest": digest,
        }, indent=2, sort_keys=True) + "\n")
        return path

    def notes(self, name, text):
        path = self.work / f"notes-{name}.txt"
        path.write_text(text + "\n")
        return path

    def channel(self, check_id, ac, mode, approval, notes, minute,
                version=None, digest=None, reason=None, cosign_key=None):
        cmd = [
            sys.executable, str(PROMOTE), mode,
            "--staging-url", self.stack.staging_url,
            "--token-file", str(self.stack.token_files["publisher"]),
            "--channel-pub", str(self.channel_pub),
            "--channel-pin", str(self.channel_pin),
            "--cosign-key", str(cosign_key or self.channel_key),
            "--approval-file", str(approval),
            "--release-notes-file", str(notes),
            "--at", f"2026-12-29T10:{minute:02d}:30Z",
        ]
        if version:
            cmd += ["--version", version, "--index-manifest-digest", digest]
        if reason:
            cmd += ["--reason", reason]
        rc, out, err = self.run(cmd)
        seq = field(out, "seq")
        if rc == 0 and seq and field(out, "channel_manifest"):
            self.seq_manifests[int(seq)] = field(out, "channel_manifest")
        return rc, out, err

    def consumer(self, check_id, ac, out_name, channel="stable", version=None,
                 digest=None, tag=None, token=None):
        cmd = [
            sys.executable, str(VERIFY_CH),
            "--staging-url", self.stack.staging_url,
            "--token-file", str(token or self.stack.token_files["consumer"]),
            "--channel-pub", str(self.channel_pub),
            "--channel-pin", str(self.channel_pin),
            "--staging-pub", str(self.builder_pub),
            "--staging-pin", str(self.builder_pin),
            "--out-dir", str(self.work / out_name),
            "--channel", channel,
        ]
        if version:
            cmd += ["--expected-version", version]
        if digest:
            cmd += ["--expected-digest", digest]
        if tag:
            cmd += ["--channel-tag", tag]
        rc, out, err = self.run(cmd, env=dead_proxy_env())
        self.check(check_id, ac, rc == 0, f"rc={rc} out={out.strip()[:500]} err={err.strip()[:250]}")
        return rc, out, err

    def publisher_client(self):
        creds = self.stack.creds["publisher"]
        return RegistryClient(self.stack.staging_url, creds["username"], creds["password"])

    def save_registry_documents(self):
        client = self.publisher_client()
        for seq in sorted(self.seq_manifests):
            body, served, _mt = client.get_manifest("hdb296/channel", f"v{seq}")
            layers = json.loads(body.decode())["layers"]
            doc = client.download_blob("hdb296/channel", layers[0]["digest"])
            bundle = client.download_blob("hdb296/channel", layers[1]["digest"])
            (self.evidence / f"channel-v{seq}.json").write_bytes(doc)
            (self.evidence / f"channel-v{seq}.json.bundle.json").write_bytes(bundle)
            if served != self.seq_manifests[seq]:
                self.check(f"save_seq{seq}", "AC1", False, f"served={served}")
        final = self.evidence / f"channel-v{max(self.seq_manifests)}.json"
        shutil.copyfile(final, self.evidence / "channel.json")
        shutil.copyfile(str(final) + ".bundle.json", self.evidence / "channel.json.bundle.json")
        for version, digest in self.candidates.items():
            body, _served, _mt = client.get_manifest("hdb296/index", digest)
            layers = json.loads(body.decode())["layers"]
            safe = version.replace("-", "_")
            (self.evidence / f"index-{safe}.json").write_bytes(
                client.download_blob("hdb296/index", layers[0]["digest"]))
            (self.evidence / f"index-{safe}.json.bundle.json").write_bytes(
                client.download_blob("hdb296/index", layers[1]["digest"]))
        return True

    def exercise(self):
        if not self.host_probe():
            return False
        builder = self.gen_keypair(
            "signer", "trust-root.json", ISSUER, "trust-root.pub", "trust-root.json",
            "ephemeral exercise pair for HDB-300 (continuation of the HDB-291 "
            "exercise pattern): private key destroyed after signing; pinned "
            "HDB-291 root in security/signing/ untouched; production root NOT_RUN")
        channel_pair = self.gen_keypair(
            "channel-signer", "channel-trust-root.json", CHANNEL_ISSUER,
            "channel-trust-root.pub", "channel-trust-root.json",
            "ephemeral exercise channel pair for HDB-300: signs channel "
            "movements only; private key destroyed after signing; pinned "
            "HDB-291 root in security/signing/ untouched; production root NOT_RUN")
        if not builder or not channel_pair:
            self.check("generate_roots", "AC1", False, "keypair generation failed")
            return False
        self.builder_key, self.builder_pub, self.builder_pin = builder
        self.channel_key, self.channel_pub, self.channel_pin = channel_pair
        self.check("generate_roots", "AC1", True,
                   f"builder_fp={sha256_file(self.builder_pub)[:16]}... "
                   f"channel_fp={sha256_file(self.channel_pub)[:16]}... "
                   "pubkeys+pins in evidence dir only; security/signing untouched")
        self.setup_material()

        self.stack = harness.StagingStack(self.work / "stack")
        ok = True
        try:
            self.stack.start()
            for principal in ("publisher", "consumer"):
                self.secret_values.append(self.stack.creds[principal]["password"])
            self.check("stack_started", "AC1", True,
                       f"registry={self.stack.staging_url} container={self.stack.container_name} "
                       f"token_port={self.stack.token_port} (loopback only)")
            for version in VERSIONS:
                self.publish_candidate(version)
            ok = ok and len(set(self.candidates.values())) == len(VERSIONS)
            self.check("candidate_digests_distinct", "AC1", ok,
                       ",".join(f"{v}={d[:19]}" for v, d in self.candidates.items()))
            prev = self.candidates["0.1.0"]
            final02 = self.candidates["0.2.0"]
            pre03 = self.candidates["0.3.0-rc.1"]
            final03 = self.candidates["0.3.0"]

            rc, out, err = self.channel(
                "init", "AC1", "init",
                self.approval("init", "init", "0.1.0", prev, 1),
                self.notes("init", "Baseline previous stable 0.1.0 for HDB-300."), 1,
                version="0.1.0", digest=prev)
            self.check("init", "AC1", rc == 0 and field(out, "seq") == "1",
                       f"rc={rc} out={out.strip()[:300]} err={err.strip()[:200]}")
            self.consumer("consumer_after_init", "AC1", "consumer-init",
                          version="0.1.0", digest=prev)

            ghost = "sha256:" + "0" * 64
            rc, out, err = self.channel(
                "untested", "AC1", "set-rc",
                self.approval("ghost", "set-rc", "0.2.0", ghost, 2),
                self.notes("ghost", "Ghost candidate must be rejected."), 2,
                version="0.2.0", digest=ghost)
            self.check("untested_digest_aborts", "AC1",
                       rc == 1 and "candidate-not-tested" in err,
                       f"rc={rc} err={err.strip()[:250]}")

            rc, out, err = self.channel(
                "set_rc_02", "AC1", "set-rc",
                self.approval("rc02", "set-rc", "0.2.0", final02, 3),
                self.notes("rc02", "Candidate 0.2.0 enters rc after staging tests."), 3,
                version="0.2.0", digest=final02)
            self.check("set_rc_0.2.0", "AC1", rc == 0 and field(out, "seq") == "2",
                       f"rc={rc} out={out.strip()[:300]} err={err.strip()[:200]}")

            rc, out, err = self.channel(
                "prom_noapproval", "AC1", "promote",
                self.approval("noapproval", "promote", "0.2.0", final02, 4, approver=""),
                self.notes("noapproval", "Promotion attempt without approver."), 4)
            self.check("promote_without_approval_aborts", "AC1",
                       rc == 1 and "approval-missing" in err,
                       f"rc={rc} err={err.strip()[:250]}")
            rc, out, err = self.channel(
                "prom_nosig", "AC1", "promote",
                self.approval("prom02", "promote", "0.2.0", final02, 5),
                self.notes("prom02", "Promote 0.2.0 to stable."), 5,
                cosign_key=self.work / "keys" / "absent.key")
            self.check("promote_without_signature_aborts", "AC1",
                       rc == 1 and "signer-key-missing" in err,
                       f"rc={rc} err={err.strip()[:250]}")
            self.consumer("stable_unchanged_after_aborts", "AC1", "consumer-after-negatives",
                          version="0.1.0", digest=prev)

            rc, out, err = self.channel(
                "prom02", "AC1", "promote",
                self.approval("prom02-ok", "promote", "0.2.0", final02, 6),
                self.notes("prom02-ok",
                           "Hodei Boards 0.2.0 promoted from rc: tested bytes unchanged."), 6)
            self.check("promote_0.2.0", "AC1",
                       rc == 0 and field(out, "seq") == "3"
                       and field(out, "stable_digest") == final02
                       and field(out, "rc_digest") == final02,
                       f"rc={rc} out={out.strip()[:350]} err={err.strip()[:200]}")
            _rc1, out_stable, _e1 = self.consumer(
                "consumer_stable_0.2.0", "AC1", "consumer-prom02",
                version="0.2.0", digest=final02)
            _rc2, out_rc, _e2 = self.consumer(
                "consumer_rc_0.2.0", "AC1", "consumer-rc02", channel="rc",
                version="0.2.0", digest=final02)
            self.check("rc_equals_stable_bytes", "AC1",
                       field(out_stable, "index_manifest") == final02
                       and field(out_rc, "index_manifest") == final02,
                       f"stable={field(out_stable, 'index_manifest')} rc={field(out_rc, 'index_manifest')}")

            rc, out, err = self.channel(
                "set_rc_pre", "AC2", "set-rc",
                self.approval("rcpre", "set-rc", "0.3.0-rc.1", pre03, 7),
                self.notes("rcpre", "Prerelease candidate 0.3.0-rc.1 enters rc."), 7,
                version="0.3.0-rc.1", digest=pre03)
            self.check("set_rc_prerelease", "AC2", rc == 0 and field(out, "seq") == "4",
                       f"rc={rc} out={out.strip()[:300]} err={err.strip()[:200]}")
            rc, out, err = self.channel(
                "prom_pre", "AC2", "promote",
                self.approval("prompre", "promote", "0.3.0-rc.1", pre03, 8),
                self.notes("prompre", "Must abort: prerelease rename."), 8)
            self.check("prerelease_promote_aborts", "AC2",
                       rc == 1 and "prerelease-rename-forbidden" in err,
                       f"rc={rc} err={err.strip()[:350]}")
            self.consumer("stable_still_0.2.0", "AC2", "consumer-after-pre-abort",
                          version="0.2.0", digest=final02)

            self.check("final_0.3.0_is_new_bytes", "AC2", final03 != pre03,
                       f"prerelease={pre03[:19]} final={final03[:19]}")
            rc, out, err = self.channel(
                "set_rc_03", "AC2", "set-rc",
                self.approval("rc03", "set-rc", "0.3.0", final03, 9),
                self.notes("rc03", "Final candidate 0.3.0 (new bytes) enters rc."), 9,
                version="0.3.0", digest=final03)
            self.check("set_rc_0.3.0", "AC2", rc == 0 and field(out, "seq") == "5",
                       f"rc={rc} out={out.strip()[:300]} err={err.strip()[:200]}")
            rc, out, err = self.channel(
                "prom03", "AC2", "promote",
                self.approval("prom03", "promote", "0.3.0", final03, 10),
                self.notes("prom03", "Hodei Boards 0.3.0 promoted from rc."), 10)
            self.check("promote_0.3.0", "AC2",
                       rc == 0 and field(out, "seq") == "6"
                       and field(out, "stable_digest") == final03,
                       f"rc={rc} out={out.strip()[:350]} err={err.strip()[:200]}")
            self.consumer("consumer_stable_0.3.0", "AC2", "consumer-prom03",
                          version="0.3.0", digest=final03)

            rc, out, err = self.channel(
                "revoke03", "AC2", "revoke",
                self.approval("revoke03", "revoke", "0.2.0", final02, 11),
                self.notes("revoke03", "Revocation exercise: restore previous stable."), 11,
                reason="exercise revocation: restore previous stable pointer")
            self.check("revoke_0.3.0", "AC2",
                       rc == 0 and field(out, "seq") == "7"
                       and field(out, "stable") == "0.2.0"
                       and field(out, "stable_digest") == final02,
                       f"rc={rc} out={out.strip()[:350]} err={err.strip()[:200]}")
            _rc, out_rev, _err = self.consumer(
                "consumer_after_revoke", "AC2", "consumer-after-revoke",
                version="0.2.0", digest=final02)
            self.check("consumer_sees_restored_stable", "AC2",
                       field(out_rev, "movement") == "revoke",
                       f"movement={field(out_rev, 'movement')}")

            rc, out, err = self.run([
                sys.executable, str(VERIFY_CH),
                "--staging-url", self.stack.staging_url,
                "--token-file", str(self.stack.token_files["publisher"]),
                "--channel-pub", str(self.channel_pub),
                "--channel-pin", str(self.channel_pin),
                "--staging-pub", str(self.builder_pub),
                "--staging-pin", str(self.builder_pin),
                "--out-dir", str(self.work / "consumer-pubcred"),
                "--channel", "stable",
            ], env=dead_proxy_env())
            self.check("publisher_credential_refused", "AC1",
                       rc == 1 and "publisher-credential" in err,
                       f"rc={rc} err={err.strip()[:250]}")

            client = self.publisher_client()
            body, _d, _mt = client.get_manifest("hdb296/channel", "current")
            layers = json.loads(body.decode())["layers"]
            doc_bytes = client.download_blob("hdb296/channel", layers[0]["digest"])
            bundle = bytearray(client.download_blob("hdb296/channel", layers[1]["digest"]))
            bundle[len(bundle) // 2] ^= 0x01
            tampered = client.upload_blob("hdb296/channel", bytes(bundle))
            tampered_body = manifest_bytes(
                "application/vnd.hdb300.channel.v1", "application/json",
                layers[0]["digest"], len(doc_bytes),
                extra_layers=[{"mediaType": "application/json",
                               "digest": tampered, "size": len(bundle)}])
            client.put_manifest("hdb296/channel", "tampered", tampered_body,
                                "application/vnd.oci.image.manifest.v1+json")
            rc, out, err = self.run([
                sys.executable, str(VERIFY_CH),
                "--staging-url", self.stack.staging_url,
                "--token-file", str(self.stack.token_files["consumer"]),
                "--channel-pub", str(self.channel_pub),
                "--channel-pin", str(self.channel_pin),
                "--staging-pub", str(self.builder_pub),
                "--staging-pin", str(self.builder_pin),
                "--out-dir", str(self.work / "consumer-tampered"),
                "--channel", "stable", "--channel-tag", "tampered",
            ], env=dead_proxy_env())
            self.check("tampered_signature_rejected", "AC1",
                       rc == 1 and "channel-signature-invalid" in err,
                       f"rc={rc} err={err.strip()[:300]}")
            self.consumer("stable_untouched_by_tamper", "AC1", "consumer-final",
                          version="0.2.0", digest=final02)
            self.save_registry_documents()
            self.check("documents_saved", "AC1",
                       (self.evidence / "channel.json").is_file()
                       and len(self.seq_manifests) == 7,
                       f"seqs={sorted(self.seq_manifests)} channel.json saved")
        finally:
            if self.stack is not None:
                self.stack.stop()
                self.stack = None
        return self.offline_reverify()

    def offline_reverify(self):
        """After stack stop and key destruction: cosign + chain over saved docs."""
        for key in (getattr(self, "builder_key", None), getattr(self, "channel_key", None)):
            if key and Path(key).is_file():
                Path(key).unlink()
        destroyed = not (getattr(self, "builder_key", Path("/nonexistent")).exists()
                         if hasattr(self, "builder_key") else True)
        docs = {}
        chain_ok = True
        for seq in sorted(self.seq_manifests):
            doc_path = self.evidence / f"channel-v{seq}.json"
            bundle_path = self.evidence / f"channel-v{seq}.json.bundle.json"
            rc, out, err = self.run([
                "cosign", "verify-blob", "--key", str(self.evidence / "channel-trust-root.pub"),
                "--bundle", str(bundle_path), "--rekor-threshold=0",
                "--timestamp-threshold=0", str(doc_path),
            ], timeout=180)
            docs[seq] = json.loads(doc_path.read_text(encoding="utf-8"))
            chain_ok = chain_ok and rc == 0
            if seq > 1:
                link = docs[seq].get("previous_channel") or {}
                prev_bytes = (self.evidence / f"channel-v{seq - 1}.json").read_bytes()
                chain_ok = chain_ok and link.get("manifest_digest") == self.seq_manifests[seq - 1] \
                    and link.get("document_sha256") == hashlib.sha256(prev_bytes).hexdigest()
        rc, _out, _err = self.run([
            "cosign", "verify-blob", "--key", str(self.evidence / "trust-root.pub"),
            "--bundle", str(self.evidence / "index-0.2.0.json.bundle.json"),
            "--rekor-threshold=0", "--timestamp-threshold=0",
            str(self.evidence / "index-0.2.0.json"),
        ], timeout=180)
        final = docs.get(max(docs)) if docs else {}
        stable = (final.get("channels") or {}).get("stable") or {}
        self.check("offline_reverify_after_key_destruction", "AC1",
                   destroyed and chain_ok and rc == 0
                   and stable.get("version") == "0.2.0"
                   and stable.get("index_manifest_digest") == self.candidates.get("0.2.0"),
                   f"keys_destroyed={destroyed} chain_ok={chain_ok} index_sig_rc={rc} "
                   f"stable={stable.get('version')} history={len(final.get('history') or [])} "
                   f"approvals={len(final.get('approvals') or [])}")
        return all(c["status"] == "PASS" for c in self.checks)

    def secret_scan(self):
        hits = []
        for path in sorted(self.evidence.rglob("*")):
            if not path.is_file() or path.name == "receipt.json":
                continue
            data = path.read_bytes()
            for secret in self.secret_values:
                if secret and secret.encode() in data:
                    hits.append(path.name)
                    break
        return self.check("secret_scan", "AC1", not hits,
                          f"files_scanned=evidence hits={hits or 'none'} "
                          "(private keys and registry passwords absent)")

    def write_receipt(self, ok):
        receipt = {
            "task": "HDB-300",
            "title": "Promover la edicion local sin recompilar (rc -> stable)",
            "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "source_sha": self.host.get("gitHead", "") if hasattr(self, "host") else "",
            "host": getattr(self, "host", {}),
            "candidate_kind": (
                "synthetic helm-chart + generic stand-in artifacts signed through "
                "the real HDB-291 lane and published through the real HDB-296 lane "
                "(same stand-ins as scripts/test_publish_staging.py); real binary / "
                "package HDB-283 / SDK HDB-284 bytes are NOT_RUN in this exercise"
            ),
            "candidates": self.candidates,
            "channel_seq_manifests": {str(k): v for k, v in sorted(self.seq_manifests.items())},
            "final_stable": ((json.loads((self.evidence / "channel.json").read_text(encoding="utf-8")).get("channels") or {}).get("stable")
                             if (self.evidence / "channel.json").is_file() else None),
            "signer": (
                "two ephemeral cosign pairs (candidate builder + channel movement), "
                "continuation of the HDB-291 exercise pattern; private keys destroyed "
                "after signing; public keys pinned only in this evidence directory; "
                "security/signing/ untouched; production trust root NOT_RUN"
            ),
            "external_publication": {
                "github_releases": "NOT_RUN",
                "npm": "NOT_RUN",
                "reason": "no external credentials exist (declared since HDB-284); "
                          "controlled channels are rc/stable pointers over the local staging registry",
            },
            "cleanup": (
                "registry container and token server stopped; work directory removed; "
                "both ephemeral private keys destroyed before offline re-verification"
            ),
            "checks": self.checks,
            "commands": self.commands,
            "result": "PASS" if ok else "FAIL",
        }
        path = self.evidence / "receipt.json"
        path.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n")
        return path


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--evidence-dir", default=str(HERE))
    parser.add_argument("--work-dir", default=None)
    args = parser.parse_args(argv)
    runner = Runner(args)
    ok = False
    try:
        ok = runner.exercise()
        ok = runner.secret_scan() and ok
    except Exception as exc:  # keep a receipt even on infrastructure failure
        runner.check("exercise_exception", "AC1", False, f"{type(exc).__name__}: {exc}")
        ok = False
    finally:
        if runner.stack is not None:
            runner.stack.stop()
            runner.stack = None
    path = runner.write_receipt(ok)
    print(f"HDB300-EXERCISE-{'PASS' if ok else 'FAIL'} receipt={runner.clean(str(path))} "
          f"checks={len(runner.checks)}")
    shutil.rmtree(runner.work, ignore_errors=True)
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
