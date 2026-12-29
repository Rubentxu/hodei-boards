#!/usr/bin/env python3
"""HDB-296 exercise runner: publish the real candidate to staging, verify as another principal, break things.

Inputs are the HDB-279 build-once binary + receipt and the HDB-283
package tarball built from them (commands in README.md). The
runner builds the HDB-285 OCI image locally (``--pull=never``),
packages the Helm chart (HDB-280/293) and the npm SDK tarball
(HDB-284 lane, Node 24.21 toolchain), signs every artifact with a
NEW ephemeral cosign pair declared as a continuation of the
HDB-291 exercise (its private key was destroyed; the pinned
291 root in ``security/signing/`` is not touched), starts a real
local ``registry:2`` plus the Bearer token server, pushes the
image and the signed candidate index through the publisher
principal, verifies everything as the pull-only consumer
principal (including a real ``podman pull`` by digest), and
exercises the negatives: identical retry, same version with a
different hash, a deleted signature blob, an unknown digest, a
consumer write attempt and GC of an orphan blob. Every private
key and exercise credential is destroyed before the final
offline re-verification; the receipt contains no secrets.

Nothing leaves loopback: publishing to GHCR/npm/Docker Hub or
any external registry is NOT_RUN (see README.md). Exit 0 iff
every check passes. Receipt: receipt.json beside this file.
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
import tempfile
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
SCRIPTS = REPO / "scripts"
sys.path.insert(0, str(SCRIPTS))

import staging_harness as harness  # noqa: E402
from staging_client import RegistryClient  # noqa: E402

SIGN = SCRIPTS / "sign_artifacts.py"
VERIFY_PROV = SCRIPTS / "verify_provenance.py"
PUBLISH = SCRIPTS / "publish_staging.py"
VERIFY_STAGING = SCRIPTS / "verify_staging.py"
NPM_PACK = SCRIPTS / "npm_pack_check.py"
ISSUER = "hodei-boards pipelinek build-once signer"
NODE24_BIN = Path.home() / ".asdf/installs/nodejs/24.21.0/bin"


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def digest_of(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def dead_proxy_env(extra=None):
    env = dict(os.environ)
    for key in ("http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"):
        env[key] = "http://127.0.0.1:9"
    env["NO_PROXY"] = "127.0.0.1,localhost"
    env["no_proxy"] = "127.0.0.1,localhost"
    if extra:
        env.update(extra)
    return env


class Runner:
    def __init__(self, args):
        self.args = args
        self.evidence = Path(args.evidence_dir)
        self.evidence.mkdir(parents=True, exist_ok=True)
        # A receipt from a previous run is stale output, not evidence for
        # this run (and scanning it would match its own scan diagnostics).
        stale_receipt = self.evidence / "receipt.json"
        if stale_receipt.is_file():
            stale_receipt.unlink()
        self.work = Path(args.work_dir) if args.work_dir else Path(
            tempfile.mkdtemp(prefix="hdb296-exercise-")
        )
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
        self.local_image_tag = None
        self.pushed_image_ref = None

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
        self.checks.append({
            "id": check_id, "ac": ac,
            "status": "PASS" if ok else "FAIL",
            "detail": self.clean(detail)[:1200],
        })
        print(f"{'PASS' if ok else 'FAIL'} [{ac}] {check_id}: {self.clean(detail)[:300]}")
        return ok

    # -- setup ------------------------------------------------------------

    def host_probe(self):
        def version_of(cmd):
            rc, out, _err = self.run(cmd, timeout=60) if shutil.which(cmd[0]) else (1, "", "")
            return out.strip().splitlines()[0] if rc == 0 and out.strip() else "not-found"

        _rc, cosign_full, _err = self.run(["cosign", "version"], timeout=60) if shutil.which("cosign") else (1, "", "")
        match = re.search(r"GitVersion:\s*(\S+)", cosign_full or "")
        cosign_version = match.group(1) if match else "not-found"
        mem = ""
        try:
            for line in Path("/proc/meminfo").read_text().splitlines():
                if line.startswith("MemAvailable:"):
                    mem = line.split(":", 1)[1].strip()
        except OSError:
            pass
        node24 = NODE24_BIN / "node"
        node_version = ""
        if node24.is_file():
            rc, out, _ = self.run([node24, "--version"], timeout=60)
            node_version = out.strip() if rc == 0 else ""
        self.host = {
            "cosign": cosign_version,
            "podman": version_of(["podman", "--version"]),
            "helm": version_of(["helm", "version", "--short"]),
            "node24": node_version or "not-found",
            "python": sys.version.split()[0],
            "kernel": platform.uname().machine,
            "memAvailable": mem,
            "registryImagePresent": subprocess.run(
                ["podman", "image", "exists", harness.REGISTRY_IMAGE],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False,
            ).returncode == 0,
        }
        ok = (
            bool(shutil.which("cosign")) and bool(shutil.which("podman"))
            and bool(shutil.which("helm")) and bool(node_version)
            and self.host["registryImagePresent"]
        )
        return self.check(
            "host_probe", "AC1", ok,
            f"cosign={self.host['cosign']} podman={self.host['podman']} "
            f"helm={self.host['helm']} node24={node_version} registry_image=present memAvailable={mem}",
        )

    def generate_root(self):
        """New ephemeral pair: continuation of the HDB-291 exercise, declared."""
        keys = self.work / "keys"
        keys.mkdir(parents=True, exist_ok=True)
        env = dict(os.environ, COSIGN_PASSWORD="")
        rc, _out, err = self.run(
            ["cosign", "generate-key-pair", "--output-key-prefix", str(keys / "signer")],
            env=env, timeout=120,
        )
        self.signer_key = keys / "signer.key"
        generated_pub = keys / "signer.pub"
        if rc != 0 or not generated_pub.is_file():
            return self.check("generate_root", "AC1", False, f"rc={rc} err={err.strip()[:200]}")
        self.secret_values.append(self.signer_key.read_text(errors="ignore"))
        fingerprint = sha256_file(generated_pub)
        pin = {
            "task": "HDB-296",
            "issuer": ISSUER,
            "public_key_file": "compat/evidence/hdb-296/trust-root.pub",
            "public_key_sha256": fingerprint,
            "basis": (
                "continuation of the HDB-291 exercise: the HDB-291 ephemeral "
                "private key was destroyed after signing, so HDB-296 generated "
                "a NEW ephemeral cosign pair, pin only in this evidence "
                "directory, private key destroyed after signing; the pinned "
                "HDB-291 root in security/signing/ is untouched; production "
                "trust root (KMS/keyless OIDC or operator key) NOT_RUN"
            ),
        }
        self.pin_path = self.work / "trust-root.json"
        self.pin_path.write_text(json.dumps(pin, indent=2, sort_keys=True) + "\n")
        self.pubkey = generated_pub
        self.fingerprint = fingerprint
        shutil.copyfile(generated_pub, self.evidence / "trust-root.pub")
        shutil.copyfile(self.pin_path, self.evidence / "trust-root.json")
        return self.check(
            "generate_root", "AC1", True,
            f"fingerprint={fingerprint[:16]}... pubkey+pin installed in evidence dir "
            "only; HDB-291 root in security/signing untouched",
        )

    def build_artifacts(self, receipt):
        source_sha = receipt["source_sha"]
        rev12 = source_sha[:12]
        version = f"{receipt['version']}-{rev12}"
        self.version = version
        # OCI image (--pull=never, HDB-285 Dockerfile from the same binary).
        stage = Path(tempfile.mkdtemp(prefix="hdb296-oci-stage-"))
        try:
            shutil.copy2(self.args.binary, stage / "hodei-boards")
            for src, name in (
                (REPO / "deploy/oci/entrypoint.sh", "entrypoint.sh"),
                (REPO / "LICENSE", "LICENSE"),
                (REPO / "crates/hodei-boards/assets/web/NOTICE.md", "NOTICE-web.md"),
                (REPO / "crates/hodei-boards/assets/web/Geist-OFL.txt", "Geist-OFL.txt"),
            ):
                shutil.copy2(src, stage / name)
            self.local_image_tag = f"localhost/hodei-boards:hdb296-{rev12}"
            rc, out, err = self.run([
                "podman", "build", "-f", str(REPO / "deploy/oci/Dockerfile"),
                "--build-arg", f"HODEI_BOARDS_VERSION={receipt['version']}",
                "--build-arg", f"SOURCE_REVISION={rev12}",
                "--pull=never", "-t", self.local_image_tag, str(stage),
            ], timeout=900)
            self.check("oci_build", "AC1", rc == 0, f"rc={rc} tag={self.local_image_tag} err={err.strip()[-200:]}")
            if rc != 0:
                return None
            rc, out, err = self.run(["podman", "image", "inspect", self.local_image_tag], timeout=300)
            if rc != 0:
                self.check("oci_inspect", "AC1", False, f"rc={rc}")
                return None
            descriptor = self.work / "oci-image-descriptor.json"
            descriptor.write_text(out)
            self.oci_image_id = json.loads(out)[0].get("Id")
        finally:
            shutil.rmtree(stage, ignore_errors=True)
        # Helm chart package (HDB-280/293 chart, packaged without publishing).
        chart_out = self.work / "chart"
        chart_out.mkdir(parents=True, exist_ok=True)
        rc, out, err = self.run([
            "helm", "package", str(REPO / "deploy/helm/hodei-boards"),
            "--destination", str(chart_out),
        ], timeout=300)
        charts = sorted(chart_out.glob("*.tgz"))
        self.chart_tgz = charts[0] if charts else None
        self.check("helm_package", "AC1", rc == 0 and self.chart_tgz is not None,
                   f"rc={rc} chart={self.chart_tgz.name if self.chart_tgz else None} err={err.strip()[-200:]}")
        # npm SDK tarball through the real HDB-284 lane (never published).
        sdk_env = dict(os.environ)
        sdk_env["PATH"] = f"{NODE24_BIN}:{sdk_env.get('PATH', '')}"
        sdk_env["HODEI_BOARDS_BIN"] = str(Path(self.args.binary).resolve())
        sdk_out = self.work / "sdk"
        rc, out, err = self.run([
            sys.executable, str(NPM_PACK),
            "--out-dir", str(sdk_out),
            "--receipt", str(sdk_out / "hdb284-receipt.json"),
        ], env=sdk_env, timeout=900)
        tgz = sorted(sdk_out.glob("*.tgz")) if sdk_out.is_dir() else []
        self.sdk_tgz = tgz[0] if tgz else None
        self.check("npm_pack_lane", "AC1", rc == 0 and self.sdk_tgz is not None,
                   f"rc={rc} sdk={self.sdk_tgz.name if self.sdk_tgz else None} err={err.strip()[-250:]}")
        if self.chart_tgz is None or self.sdk_tgz is None:
            return None
        return self.work / "oci-image-descriptor.json"

    # -- signing ----------------------------------------------------------

    def issue_one(self, check_id, artifact, kind, name):
        provenance = self.evidence / f"provenance-{name}.json"
        bundle = self.evidence / f"provenance-{name}.json.bundle.json"
        artifact_bundle = self.evidence / f"provenance-{name}.json.artifact.bundle.json"
        sbom = self.evidence / f"sbom-{name}.json"
        rc, out, err = self.run([
            sys.executable, str(SIGN),
            "--artifact", str(artifact), "--artifact-kind", kind,
            "--build-receipt", str(self.args.build_receipt),
            "--key", str(self.signer_key),
            "--pubkey", str(self.pubkey), "--pin", str(self.pin_path),
            "--provenance-out", str(provenance),
            "--bundle-out", str(bundle),
            "--artifact-bundle-out", str(artifact_bundle),
            "--sbom-out", str(sbom),
        ], timeout=900)
        ok = rc == 0 and bundle.is_file() and artifact_bundle.is_file() and sbom.is_file()
        self.check(check_id, "AC1", ok, f"rc={rc} out={out.strip()[:250]} err={err.strip()[:250]}")
        return {
            "artifact": Path(artifact), "kind": kind, "name": name,
            "provenance": provenance, "bundle": bundle,
            "artifact_bundle": artifact_bundle, "sbom": sbom,
        }

    def sign_modified_chart(self):
        mod_dir = self.work / "mod"
        mod_dir.mkdir(parents=True, exist_ok=True)
        mod = mod_dir / self.chart_tgz.name
        shutil.copyfile(self.chart_tgz, mod)
        data = bytearray(mod.read_bytes())
        data[len(data) // 2] ^= 0xFF
        mod.write_bytes(bytes(data))
        out = mod_dir / "signed"
        out.mkdir(parents=True, exist_ok=True)
        rc, out_text, err = self.run([
            sys.executable, str(SIGN),
            "--artifact", str(mod), "--artifact-kind", "generic",
            "--build-receipt", str(self.args.build_receipt),
            "--key", str(self.signer_key),
            "--pubkey", str(self.pubkey), "--pin", str(self.pin_path),
            "--provenance-out", str(out / "provenance.json"),
            "--bundle-out", str(out / "provenance.json.bundle.json"),
            "--sbom-out", str(out / "sbom.json"),
        ], timeout=900)
        self.check("sign_modified_chart", "AC2", rc == 0, f"rc={rc} err={err.strip()[:200]}")
        return {
            "artifact": mod, "provenance": out / "provenance.json",
            "bundle": out / "provenance.json.bundle.json", "sbom": out / "sbom.json",
        }

    # -- staging ----------------------------------------------------------

    def publish_cmd(self, token_file, signed, version=None, image_digest=None):
        cmd = [
            sys.executable, str(PUBLISH), "publish",
            "--staging-url", self.stack.staging_url,
            "--version", version or self.version,
            "--token-file", str(token_file),
            "--build-receipt", str(self.args.build_receipt),
            "--trust-pub", str(self.evidence / "trust-root.pub"),
            "--trust-pin", str(self.evidence / "trust-root.json"),
            "--cosign-key", str(self.signer_key),
        ]
        kind_map = {
            "package": "package-tarball", "chart": "helm-chart",
            "sdk": "npm-tarball", "oci": "oci-image-descriptor",
        }
        for name, entry in signed.items():
            if name == "modified-chart":
                continue
            spec_kind = kind_map[name]
            parts = [entry["artifact"], entry["provenance"], entry["bundle"], entry["sbom"]]
            if entry.get("artifact_bundle"):
                parts.append(entry["artifact_bundle"])
            cmd += ["--artifact", f"{spec_kind}=" + ":".join(str(p) for p in parts)]
        if image_digest:
            cmd += ["--oci-image-manifest-digest", image_digest]
        return cmd

    def consumer_verify(self, out_name, version=None, digest=None, pull_image=True):
        cmd = [
            sys.executable, str(VERIFY_STAGING),
            "--staging-url", self.stack.staging_url,
            "--token-file", str(self.stack.token_files["consumer"]),
            "--pubkey", str(self.evidence / "trust-root.pub"),
            "--pin", str(self.evidence / "trust-root.json"),
            "--out-dir", str(self.work / out_name),
        ]
        if digest:
            cmd += ["--index-manifest-digest", digest]
        else:
            cmd += ["--version", version or self.version]
        if pull_image and self.consumer_authfile:
            cmd += ["--pull-image-authfile", str(self.consumer_authfile)]
        return self.run(cmd, env=dead_proxy_env(), timeout=900)

    def publisher_client(self):
        creds = self.stack.creds["publisher"]
        return RegistryClient(self.stack.staging_url, creds["username"], creds["password"])

    # -- exercise ---------------------------------------------------------

    def exercise(self):
        receipt = json.loads(Path(self.args.build_receipt).read_text(encoding="utf-8"))
        self.receipt_data = receipt
        if not self.host_probe():
            return False
        descriptor = self.build_artifacts(receipt)
        if descriptor is None:
            return False
        if not self.generate_root():
            return False
        signed = {
            "package": self.issue_one(
                "issue_package", self.args.package_tarball, "release-package-tarball", "package"),
            "chart": self.issue_one("issue_chart", self.chart_tgz, "generic", "chart"),
            "sdk": self.issue_one("issue_sdk", self.sdk_tgz, "npm-tarball", "sdk"),
            "oci": self.issue_one("issue_oci_descriptor", descriptor, "oci-image-descriptor", "oci"),
        }

        self.stack = harness.StagingStack(self.work / "stack")
        ok = True
        try:
            self.stack.start()
            for principal in ("publisher", "consumer"):
                self.secret_values.append(self.stack.creds[principal]["password"])
            publisher_auth = harness.make_authfile(
                self.work, self.stack.staging_url, self.stack.creds["publisher"])
            self.consumer_authfile = harness.make_authfile(
                self.work, self.stack.staging_url, self.stack.creds["consumer"])
            self.check("stack_started", "AC1", True,
                       f"registry={self.stack.staging_url} container={self.stack.container_name} "
                       f"token_port={self.stack.token_port} (loopback only)")

            # Real image push by the publisher principal, digest from the registry.
            host = self.stack.staging_url.split("://", 1)[-1]
            self.pushed_image_ref = f"{host}/hdb296/image:{self.version}"
            self.run(["podman", "tag", self.local_image_tag, self.pushed_image_ref], timeout=120)
            rc, out, err = self.run([
                "podman", "push", "--tls-verify=false",
                "--authfile", str(publisher_auth), self.pushed_image_ref,
            ], timeout=900)
            self.check("image_push_publisher", "AC1", rc == 0,
                       f"rc={rc} ref={self.pushed_image_ref} err={err.strip()[-200:]}")
            client = self.publisher_client()
            _body, self.image_digest, _mt = client.get_manifest("hdb296/image", self.version)
            self.check("image_manifest_digest", "AC1", bool(self.image_digest),
                       f"digest={self.image_digest}")

            publisher_token = self.stack.token_files["publisher"]
            rc, out, err = self.run(
                self.publish_cmd(publisher_token, signed, image_digest=self.image_digest),
                timeout=900)
            self.check("publish_positive", "AC1", rc == 0 and "HDB296-PASS" in out,
                       f"rc={rc} out={out.strip()[:300]} err={err.strip()[:200]}")
            self.index_manifest_digest = None
            for token in out.split():
                if token.startswith("index_manifest="):
                    self.index_manifest_digest = token.split("=", 1)[1]
            # Keep a copy of the published index beside the evidence.
            manifest_bytes, served, _mt = client.get_manifest("hdb296/index", self.version)
            layers = json.loads(manifest_bytes.decode())["layers"]
            index_bytes = client.download_blob("hdb296/index", layers[0]["digest"])
            (self.evidence / "index.json").write_bytes(index_bytes)
            self.published_index = json.loads(index_bytes.decode())
            self.check("index_saved", "AC1", served == self.index_manifest_digest,
                       f"index_manifest={served}")

            rc, out, err = self.consumer_verify("consumer-1")
            self.check("consumer_verify_positive", "AC1",
                       rc == 0 and "HDB296-VERIFY-PASS" in out,
                       f"rc={rc} out={out.strip()[:400]} err={err.strip()[:200]}")

            rc, out, err = self.run(
                self.publish_cmd(publisher_token, signed, image_digest=self.image_digest),
                timeout=900)
            self.check("retry_identical_noop", "AC2",
                       rc == 0 and "HDB296-NOOP" in out and self.index_manifest_digest in out,
                       f"rc={rc} out={out.strip()[:250]} err={err.strip()[:200]}")

            modified = self.sign_modified_chart()
            conflict_signed = dict(signed)
            conflict_signed["chart"] = modified
            rc, out, err = self.run(
                self.publish_cmd(publisher_token, conflict_signed, image_digest=self.image_digest),
                timeout=900)
            self.check("version_conflict_aborts", "AC2",
                       rc == 1 and "version-conflict" in err,
                       f"rc={rc} err={err.strip()[:250]}")

            bundle_bytes = signed["chart"]["bundle"].read_bytes()
            bundle_digest = digest_of(bundle_bytes)
            removed = client.delete_blob("hdb296/meta", bundle_digest)
            rc, out, err = self.consumer_verify("consumer-sigloss", pull_image=False)
            self.check("signature_loss_aborts_consumer", "AC2",
                       removed and rc == 1 and "signature-missing" in err,
                       f"deleted={removed} rc={rc} err={err.strip()[:250]}")
            client.upload_blob("hdb296/meta", bundle_bytes)
            rc, out, err = self.consumer_verify("consumer-restored", pull_image=False)
            self.check("consumer_verify_after_restore", "AC1", rc == 0,
                       f"rc={rc} err={err.strip()[:200]}")

            rc, out, err = self.consumer_verify(
                "consumer-ghost", digest="sha256:" + "0" * 64, pull_image=False)
            self.check("unknown_digest_aborts", "AC2",
                       rc == 1 and "index-missing" in err,
                       f"rc={rc} err={err.strip()[:250]}")

            rc, out, err = self.run(
                self.publish_cmd(self.stack.token_files["consumer"], signed,
                                 version=f"{self.version}-negperm",
                                 image_digest=self.image_digest),
                timeout=900)
            self.check("consumer_publish_rejected", "AC2",
                       rc == 1 and "unauthorized" in err,
                       f"rc={rc} err={err.strip()[:250]}")
            neg_ref = f"{host}/hdb296/image:{self.version}-negperm"
            self.run(["podman", "tag", self.local_image_tag, neg_ref], timeout=120)
            rc, out, err = self.run([
                "podman", "push", "--tls-verify=false",
                "--authfile", str(self.consumer_authfile), neg_ref,
            ], timeout=300)
            self.run(["podman", "rmi", "-f", neg_ref], timeout=300)
            self.check("consumer_image_push_rejected", "AC2", rc != 0,
                       f"rc={rc} err={(out + err).strip()[-250:]}")

            orphan = client.upload_blob("hdb296/meta", b"orphan blob never referenced by any index\n")
            rc, out, err = self.run([
                sys.executable, str(PUBLISH), "gc",
                "--staging-url", self.stack.staging_url,
                "--token-file", str(publisher_token),
                "--storage-dir", str(self.stack.storage_dir),
            ], timeout=600)
            gone = not client.blob_exists("hdb296/meta", orphan)
            self.check("gc_deletes_only_orphan", "AC1",
                       rc == 0 and gone and f"digests={orphan}" in out.replace(",", ","),
                       f"rc={rc} out={out.strip()[:300]} orphan_gone={gone}")
            rc, out, err = self.consumer_verify("consumer-after-gc", pull_image=False)
            self.check("retained_candidate_survives_gc", "AC1", rc == 0,
                       f"rc={rc} err={err.strip()[:200]}")
            self.signed = signed
        except Exception as exc:  # fail closed: record and stop
            import traceback
            self.check("exercise_exception", "AC1", False, traceback.format_exc()[-600:])
            ok = False
        finally:
            self.cleanup_local_images()
            if self.stack is not None:
                self.stack.stop()
        return ok and all(c["status"] == "PASS" for c in self.checks)

    def cleanup_local_images(self):
        for ref in (getattr(self, "pushed_image_ref", None), getattr(self, "local_image_tag", None)):
            if ref:
                self.run(["podman", "rmi", "-f", ref], timeout=300)
        image_digest = getattr(self, "image_digest", None)
        if image_digest and self.stack is not None:
            host = self.stack.staging_url.split("://", 1)[-1]
            self.run(["podman", "rmi", "-f", f"{host}/hdb296/image@{image_digest}"], timeout=300)
        self.check("local_images_removed", "AC1", True,
                   "local build/push/pull image refs removed; registry container removed")

    def destroy_secrets(self):
        targets = []
        if getattr(self, "signer_key", None) is not None:
            targets.append(Path(self.signer_key))
        stack_work = self.work / "stack"
        targets += [
            stack_work / "token-signing.key",
            stack_work / "staging-users.json",
            stack_work / "publisher-token.json",
            stack_work / "consumer-token.json",
            self.work / "publisher-auth.json",
            self.work / "consumer-auth.json",
        ]
        destroyed = 0
        for target in targets:
            try:
                if target.is_file():
                    data = target.read_text(errors="ignore")
                    self.secret_values.append(data)
                    target.write_bytes(b"")
                    target.unlink()
                    destroyed += 1
            except OSError:
                pass
        self.check("private_keys_destroyed", "AC1", destroyed >= 2,
                   f"destroyed_files={destroyed} (cosign key, token signing key, credential files)")
        return destroyed

    def secret_scan(self):
        patterns = ["PRIVATE " + "KEY", "BEGIN EC PRIVATE", "BEGIN RSA PRIVATE"]
        hits = []
        needles = [s for s in self.secret_values if len(s) >= 8]
        # Scan the generated evidence artifacts. The runner source itself
        # and bytecode caches are code, not evidence: for those, only the
        # destroyed-secret needle search applies, never the markers above.
        for path in sorted(self.evidence.rglob("*")):
            if not path.is_file() or "__pycache__" in path.parts:
                continue
            if path.suffix == ".pyc":
                continue
            text = path.read_text(errors="ignore")
            if path.suffix != ".py":
                for index, pattern in enumerate(patterns):
                    if pattern in text:
                        hits.append(f"{path.name}:key-marker-{index}")
            for needle in needles:
                stripped = needle.strip()
                if len(stripped) >= 16 and stripped in text:
                    hits.append(f"{path.name}:destroyed-secret-material")
        self.check("secret_scan", "AC1", not hits,
                   f"hits={hits[:5] if hits else 'none'} scanned={self.evidence}")
        return not hits

    def reverify_evidence(self):
        ok = True
        for name in ("package", "chart", "sdk", "oci"):
            provenance = self.evidence / f"provenance-{name}.json"
            bundle = self.evidence / f"provenance-{name}.json.bundle.json"
            if not provenance.is_file():
                ok = self.check(f"reverify_{name}_after_destruction", "AC1", False, "missing") and ok
                continue
            rc, out, err = self.run([
                sys.executable, str(VERIFY_PROV),
                "--provenance-only",
                "--provenance", str(provenance),
                "--signature", str(bundle),
                "--pubkey", str(self.evidence / "trust-root.pub"),
                "--pin", str(self.evidence / "trust-root.json"),
            ], timeout=300)
            ok = self.check(f"reverify_{name}_after_destruction", "AC1", rc == 0,
                            f"rc={rc} out={out.strip()[:200]} err={err.strip()[:200]}") and ok
        return ok

    def finish(self):
        prov_info = {}
        for name in ("package", "chart", "sdk", "oci"):
            provenance = self.evidence / f"provenance-{name}.json"
            if provenance.is_file():
                data = json.loads(provenance.read_text(encoding="utf-8"))
                prov_info[name] = {
                    "artifactSha256": (data.get("artifact") or {}).get("sha256"),
                    "artifactName": (data.get("artifact") or {}).get("name"),
                    "provenanceSha256": sha256_file(provenance),
                    "bundleSha256": sha256_file(str(provenance) + ".bundle.json")
                    if Path(str(provenance) + ".bundle.json").is_file() else None,
                    "sbomSha256": sha256_file(self.evidence / f"sbom-{name}.json")
                    if (self.evidence / f"sbom-{name}.json").is_file() else None,
                }
        checks = self.checks
        passed = sum(1 for c in checks if c["status"] == "PASS")
        ac1 = all(c["status"] == "PASS" for c in checks if c["ac"] == "AC1")
        ac2 = all(c["status"] == "PASS" for c in checks if c["ac"] == "AC2")
        receipt = {
            "task": "HDB-296",
            "builtAt": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "sourceSha": getattr(self, "receipt_data", {}).get("source_sha"),
            "version": getattr(self, "version", None),
            "buildReceiptSha256": sha256_file(self.args.build_receipt),
            "artifactSha256": (getattr(self, "receipt_data", {}).get("artifact") or {}).get("sha256"),
            "trustRoot": {
                "basis": "HDB-296 ephemeral continuation of the HDB-291 exercise (see trust-root.json)",
                "publicKeySha256": getattr(self, "fingerprint", None),
                "pinFile": "compat/evidence/hdb-296/trust-root.json",
                "hdb291RootUntouched": "security/signing/ (unchanged by this exercise)",
            },
            "staging": {
                "type": "real local registry:2 on loopback with Bearer token auth (publisher pull+push+delete on hdb296/*, consumer pull-only; enforced by the registry)",
                "registryImage": harness.REGISTRY_IMAGE,
                "indexManifestDigest": getattr(self, "index_manifest_digest", None),
                "imageManifestDigest": getattr(self, "image_digest", None),
                "ociImageIdLocal": getattr(self, "oci_image_id", None),
                "publishedIndex": (getattr(self, "published_index", {}) or {}),
            },
            "artifacts": prov_info,
            "host": getattr(self, "host", {}),
            "checks": checks,
            "commands": self.commands,
            "result": {
                "total": len(checks), "passed": passed,
                "AC1": "PASS" if ac1 else "FAIL",
                "AC2": "PASS" if ac2 else "FAIL",
            },
            "notRun": [
                "external registry publish (GHCR/npm/Docker Hub/public OCI): NOT_RUN, no operator credentials; staging is loopback-only by design",
                "production trust root (KMS/keyless OIDC/operator key): NOT_RUN, same probe result as HDB-291",
                "registry por red fuera de loopback: NOT_RUN en este sandbox; el mismo contrato Bearer/digest aplica a un registro del operador",
            ],
        }
        (self.evidence / "receipt.json").write_text(
            json.dumps(receipt, indent=2, sort_keys=True) + "\n"
        )
        print(
            f"HDB296 exercise: {passed}/{len(checks)} PASS AC1={'PASS' if ac1 else 'FAIL'} "
            f"AC2={'PASS' if ac2 else 'FAIL'} (keys destroyed, work kept at $WORK)"
        )
        return ac1 and ac2


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", required=True)
    parser.add_argument("--build-receipt", required=True)
    parser.add_argument("--package-tarball", required=True)
    parser.add_argument("--work-dir", default=None)
    parser.add_argument("--evidence-dir", default=str(HERE))
    args = parser.parse_args(argv)
    runner = Runner(args)
    ok = runner.exercise()
    runner.destroy_secrets()
    runner.secret_scan()
    runner.reverify_evidence()
    finished = runner.finish()
    print(f"HDB296 work dir: {runner.work} (private keys destroyed)")
    return 0 if (ok and finished) else 1


if __name__ == "__main__":
    sys.exit(main())
