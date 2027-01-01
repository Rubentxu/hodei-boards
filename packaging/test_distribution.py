#!/usr/bin/env python3
"""Tests for the HDB-421 verified Linux distribution lane.

Run with: python3 packaging/test_distribution.py

Drives the real packaging lane end to end: make_package.py builds a
package and deterministic tarball from a stub release binary plus a
fake build-once receipt; scripts/sign_artifacts.py signs the tarball
with a throwaway cosign key pair in a temp directory; distribution.py
stages a test destination, resolves by version and platform and
installs from a destination copy with PATH stripped of the Rust
toolchain (simulating a clean Linux host with no checkout and no
cargo). Negatives cover the pending public channel, altered tarball,
altered provenance or signature, substituted trust root, wrong trusted
anchor, incompatible architecture and glibc (active version kept
intact), rollback to N-1 and uninstall preserving user data.

Exit 0 PASS, 1 FAIL, 2 BLOCKED (cosign unavailable).
"""

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DIST = REPO / "packaging" / "distribution.py"
MAKE_PACKAGE = REPO / "packaging" / "make_package.py"
SIGN = REPO / "scripts" / "sign_artifacts.py"
CHANNELS = REPO / "packaging" / "distribution.json"
VERSION1 = "0.1.0"
REV1 = "aaaa11112222"
VERSION2 = "0.2.0"
REV2 = "bbbb33334444"
ISSUER = "hodei-boards pipelinek build-once signer"
COSIGN = shutil.which("cosign")
MINIMAL_PATH = "/usr/bin:/bin"


def sha256_file(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def stub_binary(directory, version, revision):
    path = Path(directory) / f"hodei-boards-{revision}"
    path.write_text(
        "#!/bin/sh\n"
        'if [ "$1" = "--version" ]; then\n'
        f'  echo "hodei-boards {version} (revision {revision}, profile release)"\n'
        "  exit 0\n"
        "fi\n"
        'echo "stub hodei-boards $@"\n'
        "exit 0\n",
        encoding="utf-8",
    )
    path.chmod(0o755)
    return path


def fake_receipt(binary, version, revision):
    return {
        "task": "HDB-279",
        "source_sha": revision + "0" * 28,
        "version": version,
        "profile": "release",
        "target": "x86_64-unknown-linux-gnu",
        "artifact": {
            "path": "x86_64-unknown-linux-gnu/release/hodei-boards",
            "sha256": sha256_file(binary),
            "size_bytes": binary.stat().st_size,
        },
        "cargo_lock_sha256": "c" * 64,
        "rustc_release": "1.99.0",
        "toolchain_pin": "1.99.0",
        "glibc_required": "2.39",
        "glibc_required_basis": "symbol-versions",
        "dirty": False,
    }


def make_fake_advisory_db(directory):
    db = Path(directory) / "advisory-db"
    (db / "crates" / "fake-crate").mkdir(parents=True)
    (db / "crates" / "fake-crate" / "advisory.md").write_text("synthetic\n")

    def git(*args):
        subprocess.run(
            ["git", "-C", str(db), *args], check=True,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )

    git("init", "-q")
    git("add", "-A")
    git("-c", "user.name=probe", "-c", "user.email=probe@example.invalid",
        "commit", "-qm", "chore: synthetic advisory db")
    return db


def make_keypair(directory, prefix):
    env = dict(os.environ, COSIGN_PASSWORD="")
    proc = subprocess.run(
        [COSIGN, "generate-key-pair", "--output-key-prefix", str(Path(directory) / prefix)],
        env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
    )
    if proc.returncode != 0:
        raise AssertionError(f"cosign generate-key-pair failed: {proc.stderr}")
    return Path(directory) / f"{prefix}.key", Path(directory) / f"{prefix}.pub"


def write_pin(pubkey_path, pin_path, issuer=ISSUER):
    pin = {
        "issuer": issuer,
        "public_key_sha256": sha256_file(pubkey_path),
        "public_key_file": "trust-root.pub",
    }
    Path(pin_path).write_text(json.dumps(pin, indent=2, sort_keys=True) + "\n")
    return pin


def base_env():
    env = dict(os.environ)
    env.pop("HDB283_SIMULATE_TARGET", None)
    env.pop("HDB283_SIMULATE_GLIBC", None)
    env.pop("HDB421_EXPECTED_MANIFEST_SHA256", None)
    return env


def run(cmd, extra_env=None, cwd=None):
    env = base_env()
    if extra_env:
        env.update(extra_env)
    return subprocess.run(
        cmd, capture_output=True, text=True, timeout=180, env=env, cwd=cwd, check=False
    )


def consumer_env(extra=None):
    env = base_env()
    env["PATH"] = MINIMAL_PATH
    env["http_proxy"] = "http://127.0.0.1:9"
    env["https_proxy"] = "http://127.0.0.1:9"
    env["HTTP_PROXY"] = "http://127.0.0.1:9"
    env["HTTPS_PROXY"] = "http://127.0.0.1:9"
    env["NO_PROXY"] = "127.0.0.1,localhost"
    if extra:
        env.update(extra)
    return env


def snapshot(root):
    root = Path(root)
    if not root.exists():
        return None
    return {
        p.relative_to(root).as_posix(): sha256_file(p)
        for p in sorted(root.rglob("*"))
        if p.is_file() and not p.is_symlink()
    } | {
        f"link:{p.relative_to(root).as_posix()}": os.readlink(p)
        for p in sorted(root.rglob("*"))
        if p.is_symlink()
    }


@unittest.skipIf(COSIGN is None, "cosign not available")
class DistributionTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.work = Path(self._tmp.name)
        self.bin1 = stub_binary(self.work, VERSION1, REV1)
        self.receipt1 = self._write_receipt("receipt1.json", self.bin1, VERSION1, REV1)
        self.bin2 = stub_binary(self.work, VERSION2, REV2)
        self.receipt2 = self._write_receipt("receipt2.json", self.bin2, VERSION2, REV2)
        self.pkg1, self.tarball1 = self._make_package("pkg1", self.bin1, self.receipt1, VERSION1, REV1)
        self.pkg2, self.tarball2 = self._make_package("pkg2", self.bin2, self.receipt2, VERSION2, REV2)
        self.label1 = f"{VERSION1}-{REV1}"
        self.label2 = f"{VERSION2}-{REV2}"

        keys = self.work / "keys"
        keys.mkdir()
        self.key, self.pub = make_keypair(keys, "signer")
        self.pin = self.work / "signer-pin.json"
        write_pin(self.pub, self.pin)

        self.db = make_fake_advisory_db(self.work)
        self.audit = self.work / "audit-clean.json"
        self.audit.write_text(json.dumps({
            "database": {"advisory-count": 1691},
            "vulnerabilities": {"count": 0, "list": []},
            "warnings": {"unmaintained": [], "unsound": []},
        }))
        self.exceptions = self.work / "exceptions.json"
        self.exceptions.write_text(json.dumps({"exceptions": []}))

        self.signed1 = self._sign("signed1", self.tarball1, self.receipt1)
        self.signed2 = self._sign("signed2", self.tarball2, self.receipt2)

    def tearDown(self):
        self._tmp.cleanup()

    def _write_receipt(self, name, binary, version, revision):
        path = self.work / name
        path.write_text(json.dumps(fake_receipt(binary, version, revision), indent=2) + "\n")
        return path

    def _make_package(self, name, binary, receipt, version, revision):
        out = self.work / name
        tarball = self.work / f"hodei-boards-{version}-{revision}-linux-x86_64.tar.gz"
        proc = run([
            sys.executable, str(MAKE_PACKAGE), "--repo", str(REPO),
            "--binary", str(binary), "--receipt", str(receipt),
            "--out", str(out), "--tarball", str(tarball),
        ])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("HDB283-PASS package", proc.stdout)
        return out, tarball

    def _sign(self, name, tarball, receipt):
        out = self.work / name
        out.mkdir()
        provenance = out / "provenance.json"
        bundle = out / "provenance.json.bundle.json"
        sbom = out / "sbom.json"
        proc = run([
            sys.executable, str(SIGN),
            "--artifact", str(tarball), "--artifact-kind", "release-package-tarball",
            "--build-receipt", str(receipt),
            "--key", str(self.key), "--pubkey", str(self.pub), "--pin", str(self.pin),
            "--issuer", ISSUER,
            "--provenance-out", str(provenance),
            "--bundle-out", str(bundle), "--sbom-out", str(sbom),
            "--exceptions", str(self.exceptions),
            "--audit-json", str(self.audit), "--advisory-db", str(self.db),
        ], extra_env={"COSIGN_PASSWORD": ""})
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertIn("HDB291-PASS", proc.stdout)
        return {"provenance": provenance, "signature": bundle, "sbom": sbom}

    def stage(self, destination, pkg, tarball, receipt, signed, channel="staging"):
        return run([
            sys.executable, str(DIST), "stage",
            "--package-dir", str(pkg), "--tarball", str(tarball),
            "--destination", str(destination),
            "--provenance", str(signed["provenance"]),
            "--signature", str(signed["signature"]),
            "--sbom", str(signed["sbom"]),
            "--build-receipt", str(receipt),
            "--trust-pub", str(self.pub), "--trust-pin", str(self.pin),
            "--channel", channel,
        ])

    def resolve(self, destination, version, platform, channel="staging"):
        return run([
            sys.executable, str(destination / "distribution.py"), "resolve",
            "--catalog", str(destination / "distribution-catalog.json"),
            "--version", version, "--platform", platform, "--channel", channel,
        ], cwd=str(destination), extra_env=consumer_env())

    def install(self, destination, version, platform, prefix, anchor,
                extra_args=None, env_extra=None):
        cmd = [
            sys.executable, str(destination / "distribution.py"), "install",
            "--catalog", str(destination / "distribution-catalog.json"),
            "--version", version, "--platform", platform,
            "--prefix", str(prefix),
            "--trust-pub", str(destination / "trust-root.pub"),
            "--trust-pin", str(destination / "trust-root.json"),
        ]
        if anchor is not None:
            cmd += ["--expected-tarball-sha256", anchor]
        if extra_args:
            cmd += extra_args
        return run(cmd, cwd=str(destination), extra_env=consumer_env(env_extra))

    def test_clean_host_install_without_checkout_or_rust_toolchain(self):
        self.assertIsNone(shutil.which("cargo", path=MINIMAL_PATH))
        destination = self.work / "clean-destination"
        proc = self.stage(destination, self.pkg1, self.tarball1, self.receipt1, self.signed1)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("HDB421-STAGE-PASS", proc.stdout)
        self.assertIn("published=false", proc.stdout)
        self.assertIn("announces=false", proc.stdout)

        catalog = json.loads((destination / "distribution-catalog.json").read_text())
        self.assertEqual(catalog["channel"], "staging")
        self.assertEqual(catalog["kind"], "test-destination")
        self.assertIs(catalog["published"], False)
        self.assertIs(catalog["announcesAvailability"], False)
        self.assertEqual(catalog["publicChannel"], "pending")
        self.assertEqual(catalog["testDestination"], str(destination.resolve()))
        for tool in ("distribution.py", "install.sh", "rollback.sh", "uninstall.sh"):
            self.assertTrue((destination / tool).is_file(), tool)

        for platform in ("linux/amd64", "x86_64-unknown-linux-gnu", "linux-x86_64"):
            resolved = self.resolve(destination, VERSION1, platform)
            self.assertEqual(resolved.returncode, 0, resolved.stderr)
            self.assertIn("HDB421-RESOLVE-PASS", resolved.stdout)
            self.assertIn("public=pending", resolved.stdout)
            self.assertIn("published=false", resolved.stdout)
            self.assertIn("announces=false", resolved.stdout)
            self.assertIn(f"version={VERSION1}", resolved.stdout)
            self.assertIn(str(self.tarball1.name), resolved.stdout)

        prefix = self.work / "clean-prefix"
        proc = self.install(
            destination, VERSION1, "linux/amd64", prefix, sha256_file(self.tarball1),
            extra_args=["--expected-manifest-sha256", self._manifest_sha(destination, VERSION1)],
        )
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertIn("HDB421-VERIFY-PASS", proc.stdout)
        self.assertIn("provenance=verified", proc.stdout)
        self.assertIn("HDB421-PASS install", proc.stdout)
        self.assertIn("HDB283-PASS installed", proc.stdout)
        self.assertIn("public=pending", proc.stdout)
        self.assertIn("public_announced=no", proc.stdout)
        self.assertEqual(os.readlink(prefix / "current"), f"versions/{self.label1}")
        version = run([str(prefix / "bin" / "hodei-boards"), "--version"],
                      extra_env=consumer_env())
        self.assertEqual(version.returncode, 0, version.stderr)
        self.assertEqual(
            version.stdout.strip(),
            f"hodei-boards {VERSION1} (revision {REV1}, profile release)",
        )

    def _manifest_sha(self, destination, version):
        catalog = json.loads((destination / "distribution-catalog.json").read_text())
        return next(e["manifest"]["sha256"] for e in catalog["entries"] if e["version"] == version)

    def test_public_channel_pending_never_announces(self):
        channels = json.loads(CHANNELS.read_text())
        self.assertEqual(channels["public"]["state"], "pending")
        self.assertIs(channels["public"]["published"], False)
        self.assertIs(channels["public"]["authorized"], False)
        self.assertIs(channels["public"]["announcesAvailability"], False)
        self.assertEqual(channels["staging"]["state"], "test-only")
        self.assertIs(channels["staging"]["announcesAvailability"], False)

        refused = self.work / "public-dest"
        proc = self.stage(
            refused, self.pkg1, self.tarball1, self.receipt1, self.signed1, channel="public"
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("reason=public-channel-pending", proc.stderr)
        self.assertFalse(refused.exists())

        destination = self.work / "staging-dest"
        self.assertEqual(
            self.stage(destination, self.pkg1, self.tarball1, self.receipt1, self.signed1).returncode,
            0,
        )
        resolved = self.resolve(destination, VERSION1, "linux/amd64", channel="public")
        self.assertNotEqual(resolved.returncode, 0)
        self.assertIn("reason=public-channel-pending", resolved.stderr)
        self.assertNotIn("HDB421-RESOLVE-PASS", resolved.stdout)

        prefix = self.work / "public-prefix"
        installed = self.install(
            destination, VERSION1, "linux/amd64", prefix, sha256_file(self.tarball1),
            extra_args=["--channel", "public"],
        )
        self.assertNotEqual(installed.returncode, 0)
        self.assertIn("reason=public-channel-pending", installed.stderr)
        self.assertFalse(prefix.exists())

    def test_altered_tarball_leaves_active_version_intact(self):
        destination = self.work / "tamper-dest"
        self.assertEqual(
            self.stage(destination, self.pkg1, self.tarball1, self.receipt1, self.signed1).returncode,
            0,
        )
        self.assertEqual(
            self.stage(destination, self.pkg2, self.tarball2, self.receipt2, self.signed2).returncode,
            0,
        )
        prefix = self.work / "tamper-prefix"
        self.assertEqual(
            self.install(destination, VERSION1, "linux/amd64", prefix, sha256_file(self.tarball1)).returncode,
            0,
        )
        before = snapshot(prefix)
        anchor2 = sha256_file(self.tarball2)
        catalog = json.loads((destination / "distribution-catalog.json").read_text())
        rel = next(e["tarball"]["file"] for e in catalog["entries"] if e["version"] == VERSION2)
        target = destination / rel
        data = bytearray(target.read_bytes())
        data[-5] ^= 0xFF
        target.write_bytes(bytes(data))

        proc = self.install(destination, VERSION2, "linux/amd64", prefix, anchor2)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("reason=trusted-anchor-mismatch", proc.stderr)
        self.assertEqual(snapshot(prefix), before)
        self.assertEqual(os.readlink(prefix / "current"), f"versions/{self.label1}")

        # Wrong trusted manifest anchor is rejected before activation too.
        proc = self.install(
            destination, VERSION1, "linux/amd64", prefix, sha256_file(self.tarball1),
            extra_args=["--expected-manifest-sha256", "f" * 64],
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("reason=trusted-anchor-mismatch", proc.stderr)
        self.assertEqual(snapshot(prefix), before)

    def test_tampered_provenance_signature_and_root_rejected(self):
        destination = self.work / "prov-dest"
        self.assertEqual(
            self.stage(destination, self.pkg1, self.tarball1, self.receipt1, self.signed1).returncode, 0
        )
        self.assertEqual(
            self.stage(destination, self.pkg2, self.tarball2, self.receipt2, self.signed2).returncode, 0
        )
        prefix = self.work / "prov-prefix"
        self.assertEqual(
            self.install(destination, VERSION1, "linux/amd64", prefix, sha256_file(self.tarball1)).returncode,
            0,
        )
        before = snapshot(prefix)
        anchor2 = sha256_file(self.tarball2)
        catalog = json.loads((destination / "distribution-catalog.json").read_text())
        entry2 = next(e for e in catalog["entries"] if e["version"] == VERSION2)
        provenance = destination / entry2["provenance"]["file"]
        signature = destination / entry2["provenance"]["signature"]
        original_prov = provenance.read_bytes()
        original_sig = signature.read_bytes()

        provenance.write_bytes(original_prov.replace(b'"identity":', b'"identity": ', 1))
        proc = self.install(destination, VERSION2, "linux/amd64", prefix, anchor2)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("reason=provenance-digest-mismatch", proc.stderr)
        self.assertEqual(snapshot(prefix), before)
        provenance.write_bytes(original_prov)

        sig = json.loads(original_sig)
        original_value = sig["messageSignature"]["signature"]
        flipped = ("A" if original_value[-1] != "A" else "B")
        sig["messageSignature"]["signature"] = original_value[:-1] + flipped
        signature.write_text(json.dumps(sig))
        proc = self.install(destination, VERSION2, "linux/amd64", prefix, anchor2)
        self.assertNotEqual(proc.returncode, 0)
        self.assertTrue(
            "reason=signature-invalid" in proc.stderr or "reason=provenance-digest-mismatch" in proc.stderr,
            proc.stderr,
        )
        self.assertEqual(snapshot(prefix), before)
        signature.write_bytes(original_sig)

        other_keys = self.work / "other-keys"
        other_keys.mkdir()
        _, other_pub = make_keypair(other_keys, "other")
        other_pin = self.work / "other-pin.json"
        write_pin(other_pub, other_pin)
        proc = self.install(
            destination, VERSION2, "linux/amd64", prefix, anchor2,
            extra_args=["--trust-pub", str(other_pub), "--trust-pin", str(other_pin)],
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("reason=issuer-root-mismatch", proc.stderr)
        self.assertEqual(snapshot(prefix), before)

        missing = run([
            sys.executable, str(destination / "distribution.py"), "install",
            "--catalog", str(destination / "distribution-catalog.json"),
            "--version", VERSION2, "--platform", "linux/amd64",
            "--prefix", str(prefix),
            "--trust-pub", str(destination / "trust-root.pub"),
            "--trust-pin", str(destination / "trust-root.json"),
        ], cwd=str(destination), extra_env=consumer_env())
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("reason=trust-material-missing", missing.stderr)
        self.assertEqual(snapshot(prefix), before)

    def test_incompatible_architecture_and_glibc_leave_active_version_intact(self):
        destination = self.work / "platform-dest"
        self.assertEqual(
            self.stage(destination, self.pkg1, self.tarball1, self.receipt1, self.signed1).returncode, 0
        )
        self.assertEqual(
            self.stage(destination, self.pkg2, self.tarball2, self.receipt2, self.signed2).returncode, 0
        )
        prefix = self.work / "platform-prefix"
        self.assertEqual(
            self.install(destination, VERSION1, "linux/amd64", prefix, sha256_file(self.tarball1)).returncode,
            0,
        )
        before = snapshot(prefix)
        anchor2 = sha256_file(self.tarball2)

        proc = self.install(
            destination, VERSION2, "linux/amd64", prefix, anchor2,
            env_extra={"HDB283_SIMULATE_TARGET": "aarch64-unknown-linux-gnu"},
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("platform-mismatch", proc.stderr)
        self.assertIn("HDB421-FAIL reason=install-failed", proc.stderr)
        self.assertEqual(snapshot(prefix), before)
        self.assertEqual(os.readlink(prefix / "current"), f"versions/{self.label1}")

        proc = self.install(
            destination, VERSION2, "linux/amd64", prefix, anchor2,
            env_extra={"HDB283_SIMULATE_GLIBC": "2.36"},
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("glibc-too-old", proc.stderr)
        self.assertEqual(snapshot(prefix), before)
        self.assertEqual(os.readlink(prefix / "current"), f"versions/{self.label1}")

    def test_rollback_n_minus_1_and_uninstall_preserve_data(self):
        destination = self.work / "lifecycle-dest"
        self.assertEqual(
            self.stage(destination, self.pkg1, self.tarball1, self.receipt1, self.signed1).returncode, 0
        )
        self.assertEqual(
            self.stage(destination, self.pkg2, self.tarball2, self.receipt2, self.signed2).returncode, 0
        )
        prefix = self.work / "lifecycle-prefix"
        self.assertEqual(
            self.install(destination, VERSION1, "linux/amd64", prefix, sha256_file(self.tarball1)).returncode,
            0,
        )
        self.assertEqual(
            self.install(destination, VERSION2, "linux/amd64", prefix, sha256_file(self.tarball2)).returncode,
            0,
        )
        self.assertEqual(os.readlink(prefix / "current"), f"versions/{self.label2}")
        version = run([str(prefix / "bin" / "hodei-boards"), "--version"], extra_env=consumer_env())
        self.assertEqual(version.stdout.strip(),
                         f"hodei-boards {VERSION2} (revision {REV2}, profile release)")

        project = self.work / "sentinel-project"
        (project / "backlog").mkdir(parents=True)
        (project / "backlog" / "config.yml").write_text("project_name: sentinel\n")
        (project / "SENTINEL.txt").write_text("do not delete\n")
        sentinel_before = snapshot(project)
        (prefix / "keep-me.txt").write_text("stray in prefix\n")

        proc = run(["sh", str(destination / "rollback.sh"), str(prefix), self.label1],
                   cwd=str(destination), extra_env=consumer_env())
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(os.readlink(prefix / "current"), f"versions/{self.label1}")
        version = run([str(prefix / "bin" / "hodei-boards"), "--version"], extra_env=consumer_env())
        self.assertEqual(version.stdout.strip(),
                         f"hodei-boards {VERSION1} (revision {REV1}, profile release)")

        proc = run(["sh", str(destination / "uninstall.sh"), str(prefix)],
                   cwd=str(destination), extra_env=consumer_env())
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(snapshot(project), sentinel_before)
        self.assertEqual((prefix / "keep-me.txt").read_text(), "stray in prefix\n")
        self.assertFalse((prefix / "versions").exists())
        self.assertFalse((prefix / "current").exists() or (prefix / "current").is_symlink())

    def test_resolution_errors_unannounced_platform_and_overclaim(self):
        destination = self.work / "resolve-dest"
        self.assertEqual(
            self.stage(destination, self.pkg1, self.tarball1, self.receipt1, self.signed1).returncode, 0
        )
        missing_version = self.resolve(destination, "9.9.9", "linux/amd64")
        self.assertNotEqual(missing_version.returncode, 0)
        self.assertIn("reason=version-not-found", missing_version.stderr)
        missing_platform = self.resolve(destination, VERSION1, "aarch64-unknown-linux-gnu")
        self.assertNotEqual(missing_platform.returncode, 0)
        self.assertIn("reason=platform-not-found", missing_platform.stderr)
        unknown_channel = self.resolve(destination, VERSION1, "linux/amd64", channel="nightly")
        self.assertNotEqual(unknown_channel.returncode, 0)
        self.assertIn("reason=channel-unknown", unknown_channel.stderr)

        unannounced = self.work / "unannounced-dest"
        shutil.copytree(destination, unannounced)
        catalog_path = unannounced / "distribution-catalog.json"
        catalog = json.loads(catalog_path.read_text())
        catalog["entries"][0]["platform"]["status"] = "not-announced"
        catalog_path.write_text(json.dumps(catalog, indent=2, sort_keys=True) + "\n")
        proc = self.resolve(unannounced, VERSION1, "linux/amd64")
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("reason=platform-not-announced", proc.stderr)

        overclaim = self.work / "overclaim-dest"
        shutil.copytree(destination, overclaim)
        catalog_path = overclaim / "distribution-catalog.json"
        catalog = json.loads(catalog_path.read_text())
        catalog["published"] = True
        catalog_path.write_text(json.dumps(catalog, indent=2, sort_keys=True) + "\n")
        proc = self.resolve(overclaim, VERSION1, "linux/amd64")
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("reason=test-destination-overclaim", proc.stderr)

    def test_stage_is_idempotent_and_rejects_version_conflict(self):
        destination = self.work / "stage-dest"
        first = self.stage(destination, self.pkg1, self.tarball1, self.receipt1, self.signed1)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn("idempotent=no", first.stdout)
        second = self.stage(destination, self.pkg1, self.tarball1, self.receipt1, self.signed1)
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertIn("idempotent=yes", second.stdout)
        other = self.stage(destination, self.pkg2, self.tarball2, self.receipt2, self.signed2)
        self.assertEqual(other.returncode, 0, other.stderr)
        catalog = json.loads((destination / "distribution-catalog.json").read_text())
        self.assertEqual(len(catalog["entries"]), 2)

        conflict_dest = self.work / "conflict-dest"
        shutil.copytree(destination, conflict_dest)
        catalog_path = conflict_dest / "distribution-catalog.json"
        catalog = json.loads(catalog_path.read_text())
        for entry in catalog["entries"]:
            if entry["version"] == VERSION1:
                entry["tarball"]["sha256"] = "f" * 64
        catalog_path.write_text(json.dumps(catalog, indent=2, sort_keys=True) + "\n")
        proc = self.stage(conflict_dest, self.pkg1, self.tarball1, self.receipt1, self.signed1)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("reason=version-conflict", proc.stderr)


if __name__ == "__main__":
    if COSIGN is None:
        print("BLOCKED cosign not available for the HDB-421 distribution lane test")
        sys.exit(2)
    unittest.main(verbosity=2)
