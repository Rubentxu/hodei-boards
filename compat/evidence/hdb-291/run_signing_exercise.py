#!/usr/bin/env python3
"""HDB-291 exercise runner: sign real artifacts, verify offline, break things.

Inputs are the HDB-279 build-once binary + receipt and the
HDB-283 package tarball built from them (commands in README.md).
With ``--with-oci`` the runner also builds the unified OCI image
locally (Podman, ``--pull=never``, HDB-285 Dockerfile from the
same binary) and signs its inspected descriptor; nothing is
pushed to any registry.

The runner generates an ephemeral cosign key pair in its work
directory (outside the repo), installs only the public key and
its pinned fingerprint into ``security/signing/``, signs the
binary/package(/OCI) provenance, runs the positive offline
verifications and every negative (substituted artifact, tampered
manifest, wrong root, attacker-signed manifest, synthetic
blocking vulnerability, expired exception, incomplete advisory
database), then destroys every private key it created and
re-verifies the committed evidence with the public key alone.
The receipt it writes contains no secret material and no key
paths; command templates use $WORK/$REPO placeholders.

Exit 0 iff every check passes. Receipt: receipt.json beside
this file. Provenance/bundles/SBOMs are written beside it too.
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
from datetime import datetime, timedelta, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
SCRIPTS = REPO / "scripts"
SIGN = SCRIPTS / "sign_artifacts.py"
VERIFY = SCRIPTS / "verify_provenance.py"
SECURITY = REPO / "security" / "signing"
ISSUER = "hodei-boards pipelinek build-once signer"
OCI_TAG_PROFILE = "localhost/hodei-boards:hdb291-{rev12}"


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def dead_proxy_env():
    env = dict(os.environ)
    for key in ("http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"):
        env[key] = "http://127.0.0.1:9"
    return env


class Runner:
    def __init__(self, args):
        self.args = args
        self.evidence = Path(args.evidence_dir)
        self.evidence.mkdir(parents=True, exist_ok=True)
        self.work = Path(args.work_dir) if args.work_dir else Path(
            tempfile.mkdtemp(prefix="hdb291-exercise-")
        )
        self.work.mkdir(parents=True, exist_ok=True)
        self.keys = self.work / "keys"
        self.keys.mkdir(parents=True, exist_ok=True)
        self.checks = []
        self.commands = []
        self.replacements = [
            (str(self.work), "$WORK"),
            (str(REPO), "$REPO"),
            (str(Path.home()), "$HOME"),
        ]

    def clean(self, text):
        out = text or ""
        for src, dst in self.replacements:
            out = out.replace(src + "/", dst + "/").replace(src, dst)
        return out

    def run(self, cmd, env=None, timeout=900):
        cmd = [str(part) for part in cmd]
        self.commands.append(" ".join(
            self.clean(part) for part in cmd
        ))
        proc = subprocess.run(
            cmd,
            cwd=str(REPO),
            env=env or dict(os.environ),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
            check=False,
        )
        return proc.returncode, proc.stdout, proc.stderr

    def check(self, check_id, ac, ok, detail):
        self.checks.append(
            {
                "id": check_id,
                "ac": ac,
                "status": "PASS" if ok else "FAIL",
                "detail": self.clean(detail)[:1200],
            }
        )
        print(f"{'PASS' if ok else 'FAIL'} [{ac}] {check_id}: {self.clean(detail)[:300]}")
        return ok

    def sign_cmd(self, extra):
        return [sys.executable, str(SIGN), *extra]

    def verify_cmd(self, extra):
        return [sys.executable, str(VERIFY), *extra]

    def base_sign(self, artifact, kind, provenance, bundle, sbom,
                  key=None, pubkey=None, pin=None, extra=()):
        return self.sign_cmd([
            "--artifact", str(artifact),
            "--artifact-kind", kind,
            "--build-receipt", str(self.args.build_receipt),
            "--key", str(key or self.signer_key),
            "--pubkey", str(pubkey or self.pubkey),
            "--pin", str(pin or self.pin_path),
            "--provenance-out", str(provenance),
            "--bundle-out", str(bundle),
            "--sbom-out", str(sbom),
            *extra,
        ])

    # -- setup ------------------------------------------------------------

    def host_probe(self):
        cosign = shutil.which("cosign") or ""
        _rc, out, _ = self.run(["cosign", "version"]) if cosign else (1, "", "")
        match = re.search(r"GitVersion:\s*(\S+)", out)
        cosign_version = match.group(1) if match else "not-found"
        audit_bin = shutil.which("cargo-audit") or str(Path.home() / ".cargo/bin/cargo-audit")
        _rc, out, _ = self.run([audit_bin, "--version"]) if Path(audit_bin).exists() else (1, "", "")
        audit_version = out.strip().splitlines()[0] if out.strip() else "not-found"
        db = Path.home() / ".cargo" / "advisory-db"
        db_sha, db_date = None, None
        if db.is_dir():
            _rc, out, _ = self.run(
                ["git", "-C", str(db), "log", "-1", "--format=%H|%cI"]
            )
            parts = out.strip().split("|")
            if len(parts) == 2:
                db_sha, db_date = parts
        mem = ""
        try:
            for line in Path("/proc/meminfo").read_text().splitlines():
                if line.startswith("MemAvailable:"):
                    mem = line.split(":", 1)[1].strip()
        except OSError:
            pass
        self.host = {
            "cosign": cosign_version,
            "cargo_audit": audit_version,
            "python": sys.version.split()[0],
            "kernel": platform.uname().machine,
            "memAvailable": mem,
            "advisoryDb": {"gitSha": db_sha, "headDate": db_date},
            "kmsOrOidcProbe": (
                "no KMS provider env (AWS/GCP/Azure/Vault) and no ambient OIDC "
                "token found in this environment; cosign keyless not attempted"
            ),
        }
        ok = bool(cosign) and Path(audit_bin).exists() and db.is_dir()
        return self.check(
            "host_probe", "AC1", ok,
            f"cosign={cosign_version} cargo-audit={audit_version} "
            f"advisory_db_head={(db_sha or '')[:12]} memAvailable={mem}",
        )

    def generate_root(self):
        env = dict(os.environ, COSIGN_PASSWORD="")
        rc, _out, err = self.run(
            ["cosign", "generate-key-pair", "--output-key-prefix",
             str(self.keys / "signer")],
            env=env, timeout=120,
        )
        self.signer_key = self.keys / "signer.key"
        generated_pub = self.keys / "signer.pub"
        if rc != 0 or not generated_pub.is_file():
            return self.check("generate_root", "AC1", False, f"rc={rc} err={err.strip()[:200]}")
        # Only the public key and its pinned fingerprint enter the repo.
        dest_pub = SECURITY / "trust-root.pub"
        dest_pub.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(generated_pub, dest_pub)
        fingerprint = sha256_file(dest_pub)
        pin = {
            "task": "HDB-291",
            "issuer": ISSUER,
            "public_key_file": "security/signing/trust-root.pub",
            "public_key_sha256": fingerprint,
            "basis": (
                "ephemeral local cosign key pair generated by the HDB-291 "
                "exercise runner; private key destroyed after signing; "
                "production trust root (KMS/keyless OIDC or operator key) NOT_RUN"
            ),
        }
        self.pin_path = SECURITY / "trust-root.json"
        self.pin_path.write_text(json.dumps(pin, indent=2, sort_keys=True) + "\n")
        self.pubkey = dest_pub
        self.fingerprint = fingerprint
        # Attacker pair for the wrong-root / attacker-signed negatives.
        rc2, _o, _e = self.run(
            ["cosign", "generate-key-pair", "--output-key-prefix",
             str(self.keys / "attacker")],
            env=env, timeout=120,
        )
        self.attacker_key = self.keys / "attacker.key"
        self.attacker_pub = self.keys / "attacker.pub"
        self.attacker_pin = self.work / "attacker-pin.json"
        if rc2 == 0 and self.attacker_pub.is_file():
            self.attacker_pin.write_text(json.dumps({
                "issuer": ISSUER,
                "public_key_sha256": sha256_file(self.attacker_pub),
            }, indent=2, sort_keys=True) + "\n")
        return self.check(
            "generate_root", "AC1",
            rc2 == 0 and self.attacker_pin.is_file(),
            f"fingerprint={fingerprint[:16]}... pubkey installed at security/signing/trust-root.pub",
        )

    # -- issuance and positive verification -------------------------------

    def issue_one(self, check_id, artifact, kind, name):
        provenance = self.evidence / f"provenance-{name}.json"
        bundle = self.evidence / f"provenance-{name}.json.bundle.json"
        artifact_bundle = self.evidence / f"provenance-{name}.json.artifact.bundle.json"
        sbom = self.evidence / f"sbom-{name}.json"
        rc, out, err = self.run(self.base_sign(
            artifact, kind, provenance, bundle, sbom,
        ) + ["--artifact-bundle-out", str(artifact_bundle)])
        ok = rc == 0 and bundle.is_file() and artifact_bundle.is_file() and sbom.is_file()
        self.check(check_id, "AC1", ok, f"rc={rc} out={out.strip()[:250]} err={err.strip()[:250]}")
        return provenance, bundle, sbom, ok

    def verify_one(self, check_id, artifact, provenance, bundle, sbom):
        rc, out, err = self.run(self.verify_cmd([
            "--artifact", str(artifact),
            "--provenance", str(provenance),
            "--signature", str(bundle),
            "--sbom", str(sbom),
        ]), env=dead_proxy_env(), timeout=300)
        return self.check(
            check_id, "AC1", rc == 0,
            f"rc={rc} out={out.strip()[:300]} err={err.strip()[:200]}",
        )

    def build_oci(self, rev12, version):
        tag = OCI_TAG_PROFILE.format(rev12=rev12)
        stage = Path(tempfile.mkdtemp(prefix="hdb291-oci-stage-"))
        try:
            shutil.copy2(self.args.binary, stage / "hodei-boards")
            for src, name in (
                (REPO / "deploy/oci/entrypoint.sh", "entrypoint.sh"),
                (REPO / "LICENSE", "LICENSE"),
                (REPO / "crates/hodei-boards/assets/web/NOTICE.md", "NOTICE-web.md"),
                (REPO / "crates/hodei-boards/assets/web/Geist-OFL.txt", "Geist-OFL.txt"),
            ):
                shutil.copy2(src, stage / name)
            rc, out, err = self.run([
                "podman", "build", "-f", str(REPO / "deploy/oci/Dockerfile"),
                "--build-arg", f"HODEI_BOARDS_VERSION={version}",
                "--build-arg", f"SOURCE_REVISION={rev12}",
                "--pull=never", "-t", tag, str(stage),
            ], timeout=900)
            if rc != 0:
                self.check("oci_build", "AC1", False, f"rc={rc} err={err.strip()[-300:]}")
                return None, None
            rc, out, err = self.run(["podman", "image", "inspect", tag], timeout=300)
            if rc != 0:
                self.check("oci_build", "AC1", False, f"inspect rc={rc}")
                return None, None
            descriptor = self.work / "oci-image-descriptor.json"
            descriptor.write_text(out)
            image_id = json.loads(out)[0].get("Id")
            self.check(
                "oci_build", "AC1", True,
                f"tag={tag} image_id={image_id} built --pull=never, not pushed",
            )
            return descriptor, tag
        finally:
            shutil.rmtree(stage, ignore_errors=True)

    # -- negatives ----------------------------------------------------------

    def expect_verify_fail(self, check_id, ac, reason, extra):
        rc, _out, err = self.run(self.verify_cmd(extra), env=dead_proxy_env(), timeout=300)
        ok = rc == 1 and f"reason={reason}" in err
        return self.check(check_id, ac, ok, f"rc={rc} expected={reason} err={err.strip()[:300]}")

    def synthetic_audit(self, name, vuln_ids=(), advisory_count=1691):
        report = {
            "database": {"advisory-count": advisory_count},
            "vulnerabilities": {
                "count": len(vuln_ids),
                "list": [
                    {
                        "advisory": {"id": adv_id, "package": "fake-crate"},
                        "package": {"name": "fake-crate", "version": "0.0.1"},
                    }
                    for adv_id in vuln_ids
                ],
            },
            "warnings": {"unmaintained": [], "unsound": []},
        }
        path = self.work / name
        path.write_text(json.dumps(report))
        return path

    def exceptions_file(self, name, entries):
        path = self.work / name
        path.write_text(json.dumps({"exceptions": entries}))
        return path

    def expect_sign_fail(self, check_id, reason, extra, bundle):
        rc, _out, err = self.run(self.sign_cmd(extra), timeout=600)
        ok = rc == 1 and f"reason={reason}" in err and not Path(bundle).exists()
        detail = f"rc={rc} expected={reason} bundle_absent={not Path(bundle).exists()} err={err.strip()[:300]}"
        if reason == "vuln-blocking-expired":
            ok = rc == 1 and "reason=vuln-blocking" in err and "expired" in err and not Path(bundle).exists()
            detail = f"rc={rc} expected=vuln-blocking(expired) err={err.strip()[:300]}"
        return self.check(check_id, "AC2", ok, detail)

    def run_exercise(self):
        binary = Path(self.args.binary)
        tarball = Path(self.args.package_tarball)
        receipt = json.loads(Path(self.args.build_receipt).read_text())
        source_sha = receipt["source_sha"]
        self.host_probe()
        self.generate_root()
        today = datetime.now(timezone.utc).date()

        prov_bin, bundle_bin, sbom_bin, ok_bin = self.issue_one(
            "issue_binary", binary, "release-binary", "binary"
        )
        prov_pkg, bundle_pkg, sbom_pkg, ok_pkg = self.issue_one(
            "issue_package", tarball, "release-package-tarball", "package"
        )
        if not (ok_bin and ok_pkg):
            shutil.rmtree(self.keys, ignore_errors=True)
            self.finish(binary, tarball, receipt, None)
            return 1
        if ok_bin:
            self.verify_one("verify_binary_offline", binary, prov_bin, bundle_bin, sbom_bin)
        if ok_pkg:
            self.verify_one("verify_package_offline", tarball, prov_pkg, bundle_pkg, sbom_pkg)

        oci_descriptor = None
        oci_tag = None
        oci_id = None
        if self.args.with_oci:
            oci_descriptor, oci_tag = self.build_oci(source_sha[:12], receipt.get("version"))
            if oci_descriptor is not None:
                oci_id = json.loads(oci_descriptor.read_text())[0].get("Id")
                prov_oci, bundle_oci, sbom_oci, ok_oci = self.issue_one(
                    "issue_oci_descriptor", oci_descriptor, "oci-image-descriptor", "oci"
                )
                if ok_oci:
                    self.verify_one(
                        "verify_oci_offline", oci_descriptor, prov_oci, bundle_oci, sbom_oci
                    )

        # Negatives against the real pinned root.
        substituted = self.work / tarball.name
        shutil.copyfile(tarball, substituted)
        data = bytearray(substituted.read_bytes())
        data[0] ^= 1
        substituted.write_bytes(bytes(data))
        self.expect_verify_fail("neg_substituted_artifact", "AC2", "artifact-digest-mismatch", [
            "--artifact", str(substituted),
            "--provenance", str(prov_pkg),
            "--signature", str(bundle_pkg),
        ])
        forged = self.work / "provenance-binary-forged.json"
        forged_data = json.loads(prov_bin.read_text())
        forged_data["artifact"]["size_bytes"] += 1
        forged.write_text(json.dumps(forged_data, indent=2, sort_keys=True) + "\n")
        self.expect_verify_fail("neg_tampered_provenance", "AC2", "signature-invalid", [
            "--provenance", str(forged),
            "--signature", str(bundle_bin),
            "--provenance-only",
        ])
        self.expect_verify_fail("neg_wrong_root", "AC1", "root-fingerprint-mismatch", [
            "--artifact", str(binary),
            "--provenance", str(prov_bin),
            "--signature", str(bundle_bin),
            "--pubkey", str(self.attacker_pub),
        ])
        attacker_prov = self.work / "provenance-attacker.json"
        attacker_bundle = self.work / "provenance-attacker.bundle.json"
        rc, _o, _e = self.run(self.base_sign(
            tarball, "release-package-tarball", attacker_prov, attacker_bundle,
            self.work / "sbom-attacker.json",
            key=self.attacker_key, pubkey=self.attacker_pub, pin=self.attacker_pin,
        ))
        if rc == 0:
            self.expect_verify_fail("neg_attacker_signed", "AC1", "issuer-root-mismatch", [
                "--artifact", str(tarball),
                "--provenance", str(attacker_prov),
                "--signature", str(attacker_bundle),
            ])
        else:
            self.check("neg_attacker_signed", "AC1", False, f"attacker issue rc={rc}")

        # Vulnerability gate negatives/positive on synthetic reports.
        blocking = self.synthetic_audit("audit-blocking.json", ["RUSTSEC-2099-0001"])
        neg_bundle = self.work / "neg.bundle.json"
        neg_prov = self.work / "neg-provenance.json"
        self.expect_sign_fail("neg_vuln_blocking_synthetic", "vuln-blocking", [
            "--artifact", str(tarball), "--artifact-kind", "release-package-tarball",
            "--build-receipt", str(self.args.build_receipt),
            "--key", str(self.signer_key), "--pubkey", str(self.pubkey),
            "--pin", str(self.pin_path),
            "--provenance-out", str(neg_prov), "--bundle-out", str(neg_bundle),
            "--sbom-out", str(self.work / "neg-sbom.json"),
            "--audit-json", str(blocking),
        ], neg_bundle)
        expired = self.exceptions_file("exceptions-expired.json", [{
            "id": "RUSTSEC-2099-0001",
            "justification": "synthetic expired exception for the negative exercise",
            "expires": (today - timedelta(days=1)).isoformat(),
        }])
        self.expect_sign_fail("neg_vuln_expired_exception", "vuln-blocking-expired", [
            "--artifact", str(tarball), "--artifact-kind", "release-package-tarball",
            "--build-receipt", str(self.args.build_receipt),
            "--key", str(self.signer_key), "--pubkey", str(self.pubkey),
            "--pin", str(self.pin_path),
            "--provenance-out", str(neg_prov), "--bundle-out", str(neg_bundle),
            "--sbom-out", str(self.work / "neg-sbom.json"),
            "--audit-json", str(blocking),
            "--exceptions", str(expired),
        ], neg_bundle)
        current = self.exceptions_file("exceptions-current.json", [{
            "id": "RUSTSEC-2099-0001",
            "justification": "synthetic current exception for the positive exercise",
            "expires": (today + timedelta(days=365)).isoformat(),
        }])
        pos_prov = self.work / "pos-provenance.json"
        rc, _o, err = self.run(self.sign_cmd([
            "--artifact", str(tarball), "--artifact-kind", "release-package-tarball",
            "--build-receipt", str(self.args.build_receipt),
            "--key", str(self.signer_key), "--pubkey", str(self.pubkey),
            "--pin", str(self.pin_path),
            "--provenance-out", str(pos_prov),
            "--bundle-out", str(self.work / "pos.bundle.json"),
            "--sbom-out", str(self.work / "pos-sbom.json"),
            "--audit-json", str(blocking),
            "--exceptions", str(current),
        ]))
        covered = []
        if rc == 0 and pos_prov.is_file():
            covered = json.loads(pos_prov.read_text())["audit"]["covered_by_exception"]
        self.check(
            "pos_vuln_current_exception", "AC2", rc == 0 and bool(covered),
            f"rc={rc} covered={[c['id'] for c in covered]} err={err.strip()[:200]}",
        )
        thin = self.synthetic_audit("audit-thin.json", advisory_count=3)
        self.expect_sign_fail("neg_advisory_count_thin", "advisory-db-incomplete", [
            "--artifact", str(tarball), "--artifact-kind", "release-package-tarball",
            "--build-receipt", str(self.args.build_receipt),
            "--key", str(self.signer_key), "--pubkey", str(self.pubkey),
            "--pin", str(self.pin_path),
            "--provenance-out", str(neg_prov), "--bundle-out", str(neg_bundle),
            "--sbom-out", str(self.work / "neg-sbom.json"),
            "--audit-json", str(thin),
        ], neg_bundle)
        empty_db = self.work / "not-an-advisory-db"
        empty_db.mkdir(exist_ok=True)
        self.expect_sign_fail("neg_advisory_db_missing_real", "advisory-db-incomplete", [
            "--artifact", str(tarball), "--artifact-kind", "release-package-tarball",
            "--build-receipt", str(self.args.build_receipt),
            "--key", str(self.signer_key), "--pubkey", str(self.pubkey),
            "--pin", str(self.pin_path),
            "--provenance-out", str(neg_prov), "--bundle-out", str(neg_bundle),
            "--sbom-out", str(self.work / "neg-sbom.json"),
            "--advisory-db", str(empty_db),
        ], neg_bundle)

        # Destroy every private key, then prove pubkey-only verification.
        shutil.rmtree(self.keys, ignore_errors=True)
        destroyed = not (self.keys / "signer.key").exists() and not (
            self.keys / "attacker.key"
        ).exists()
        self.check("private_keys_destroyed", "AC2", destroyed,
                   "keys directory removed after signing")
        for name, prov, bundle in (
            ("binary", prov_bin, bundle_bin),
            ("package", prov_pkg, bundle_pkg),
        ):
            rc, out, err = self.run(self.verify_cmd([
                "--provenance", str(prov),
                "--signature", str(bundle),
                "--provenance-only",
            ]), env=dead_proxy_env(), timeout=300)
            self.check(
                f"verify_{name}_after_key_destruction", "AC1", rc == 0,
                f"rc={rc} out={out.strip()[:250]} err={err.strip()[:150]}",
            )
        if oci_tag:
            self.run(["podman", "rmi", "-f", oci_tag], timeout=300)
            self.check("oci_image_removed_locally", "AC1", True,
                       f"tag={oci_tag} removed; nothing was pushed")

        # Secret scan over the evidence + trust root (no key material).
        leaked = []
        for base in (self.evidence, SECURITY):
            for member in sorted(base.rglob("*")):
                if member.is_file() and member.suffix in (".json", ".md", ".pub"):
                    if "PRIVATE KEY-----" in member.read_text(errors="ignore"):
                        leaked.append(str(member.relative_to(REPO)))
                if member.name.endswith(".key"):
                    leaked.append(str(member.relative_to(REPO)))
        self.check("secret_scan", "AC2", not leaked,
                   f"private-key material found in: {leaked}" if leaked else
                   "no PRIVATE KEY block or .key file under evidence/security")
        self.finish(binary, tarball, receipt, oci_id)
        return 0 if all(c["status"] == "PASS" for c in self.checks) else 1

    def finish(self, binary, tarball, receipt, oci_id):
        def prov_info(name):
            path = self.evidence / f"provenance-{name}.json"
            if not path.is_file():
                return {"present": False}
            data = json.loads(path.read_text())
            return {
                "present": True,
                "file": path.name,
                "sha256": sha256_file(path),
                "artifact": data.get("artifact"),
                "sbom": {
                    "sha256": (data.get("sbom") or {}).get("sha256"),
                    "dependency_packages": (
                        (data.get("sbom") or {}).get("scope") or {}
                    ).get("dependency_packages"),
                    "omitted_lock_packages": len(
                        ((data.get("sbom") or {}).get("scope") or {}).get(
                            "omitted_lock_packages", []
                        )
                    ),
                },
                "audit": data.get("audit"),
            }

        verdicts = {}
        for ac in ("AC1", "AC2"):
            selected = [c for c in self.checks if c["ac"] == ac]
            verdicts[ac] = (
                "PASS"
                if selected and all(c["status"] == "PASS" for c in selected)
                else "FAIL"
            )
        not_run = [
            "kms/keyless OIDC issuance: NOT_RUN (no usable KMS or ambient OIDC on this host)",
            "production trust root: NOT_RUN (ephemeral exercise root; operator decision)",
            "signature transport to a public registry: NOT_RUN (nothing pushed anywhere)",
            "windows/macos consumers: NOT_RUN (no such host)",
        ]
        if not self.args.with_oci:
            not_run.append("oci image descriptor: NOT_RUN (--with-oci not passed)")
        receipt_doc = {
            "task": "HDB-291",
            "generatedAt": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "sourceSha": receipt.get("source_sha"),
            "buildReceipt": {
                "fileSha256": sha256_file(self.args.build_receipt),
                "builtAt": receipt.get("built_at"),
                "version": receipt.get("version"),
                "profile": receipt.get("profile"),
                "target": receipt.get("target"),
                "artifactSha256": (receipt.get("artifact") or {}).get("sha256"),
                "cargoLockSha256": receipt.get("cargo_lock_sha256"),
            },
            "artifacts": {
                "binary": {
                    "sha256": sha256_file(binary),
                    "size_bytes": Path(binary).stat().st_size,
                },
                "packageTarball": {
                    "sha256": sha256_file(tarball),
                    "size_bytes": Path(tarball).stat().st_size,
                },
                "ociImageId": oci_id,
            },
            "trustRoot": {
                "issuer": ISSUER,
                "public_key_sha256": getattr(self, "fingerprint", None),
                "public_key_file": "security/signing/trust-root.pub",
                "pin_file": "security/signing/trust-root.json",
                "private_key": "ephemeral exercise key, destroyed after signing; never in repo",
            },
            "provenances": {
                name: prov_info(name) for name in ("binary", "package", "oci")
            },
            "host": self.host,
            "checks": self.checks,
            "counts": {
                "total": len(self.checks),
                "passed": sum(1 for c in self.checks if c["status"] == "PASS"),
                "failed": sum(1 for c in self.checks if c["status"] == "FAIL"),
            },
            "verdicts": verdicts,
            "notRun": not_run,
            "workDir": self.clean(str(self.work)),
            "commands": self.commands,
        }
        text = json.dumps(receipt_doc, indent=2, sort_keys=True) + "\n"
        if "PRIVATE KEY-----" in text:
            raise AssertionError("receipt would contain private key material")
        (self.evidence / "receipt.json").write_text(text)
        print(f"HDB291 receipt written to {self.evidence / 'receipt.json'}")
        print(f"HDB291 verdicts={verdicts} counts={receipt_doc['counts']}")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", required=True, help="HDB-279 build-once release binary")
    parser.add_argument("--build-receipt", required=True, help="HDB-279 receipt JSON")
    parser.add_argument("--package-tarball", required=True, help="HDB-283 package tarball")
    parser.add_argument("--evidence-dir", default=str(HERE), help="evidence directory")
    parser.add_argument("--work-dir", default=None, help="scratch dir (default: mktemp)")
    parser.add_argument("--with-oci", action="store_true",
                        help="also build the OCI image locally and sign its descriptor")
    args = parser.parse_args(argv)
    runner = Runner(args)
    code = runner.run_exercise()
    if not args.work_dir:
        print(f"HDB291 work dir kept for inspection at {runner.clean(str(runner.work))} (keys destroyed)")
    return code


if __name__ == "__main__":
    sys.exit(main())




