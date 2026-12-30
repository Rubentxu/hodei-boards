#!/usr/bin/env python3
"""Offline tests for verify_kit.py (HDB-306).

Builds a minimal synthetic kit in a tempdir (real cosign bundles
over a tiny manifest/provenances, a one-blob OCI layout, an SPDX
stub) and exercises the verifier's positive path plus its
fail-closed negatives through the real CLI: tampered file,
missing piece, tampered manifest signature, wrong trust root,
wrong catalog digest (manifest resigned over the wrong catalog,
the builder-bug shape), unlisted file, a ':latest' reference and
the external fingerprint anchor (correct fingerprint passes; a
wrong one and a fully substituted root fail -- the latter passes
internal-only checks, which is exactly why the anchor exists).
The happy path runs under a dead proxy, proving no network.

Run: python3 deploy/disconnected-kit/test_verify_kit.py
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

HERE = Path(__file__).resolve().parent
VERIFY = HERE / "verify_kit.py"
COSIGN = shutil.which("cosign")
ISSUER = "hodei-boards disconnected kit signer (HDB-306)"


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    return sha256_bytes(Path(path).read_bytes())


def dead_proxy_env():
    env = dict(os.environ)
    for key in ("http_proxy", "https_proxy", "HTTP_PROXY",
                "HTTPS_PROXY"):
        env[key] = "http://127.0.0.1:9"
    env.setdefault("COSIGN_PASSWORD", "")
    return env


class KitFactory:
    """Assemble a synthetic kit; `catalog_digest_delta` flips the
    catalog app digest before the manifest is signed."""

    def __init__(self, root, catalog_digest_delta=False):
        self.root = Path(root)
        self.sign_dir = self.root / "tmp-signing"
        self.kit = self.root / "kit"
        self.sign_dir.mkdir(parents=True)
        self.kit.mkdir()
        self.catalog_digest_delta = catalog_digest_delta
        self._keypair()
        self._pieces()
        self._provenances()
        self._catalog()
        self._manifest_and_sign()

    def _keypair(self):
        prefix = self.sign_dir / "cosign"
        proc = subprocess.run(
            [COSIGN, "generate-key-pair", "--output-key-prefix",
             str(prefix)], env=dead_proxy_env(),
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        assert proc.returncode == 0, proc.stderr
        self.key = self.sign_dir / "cosign.key"
        pub = subprocess.run(
            [COSIGN, "public-key", "--key", str(self.key)],
            env=dead_proxy_env(), stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True)
        assert pub.returncode == 0, pub.stderr
        (self.kit / "trust-root.pub").write_text(pub.stdout)
        self.fingerprint = sha256_file(self.kit / "trust-root.pub")
        pin = {"issuer": ISSUER,
               "public_key_file": "trust-root.pub",
               "public_key_sha256": self.fingerprint,
               "basis": "unit-test ephemeral key", "task": "HDB-306"}
        (self.kit / "trust-root.json").write_text(
            json.dumps(pin, indent=2, sort_keys=True) + "\n")
        config = self.sign_dir / "signing-config.json"
        proc = subprocess.run(
            [COSIGN, "signing-config", "create", "--out", str(config)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        assert proc.returncode == 0, proc.stderr
        self.config = config

    def sign_blob(self, target, bundle):
        proc = subprocess.run(
            [COSIGN, "sign-blob", "--key", str(self.key),
             "--signing-config", str(self.config),
             "--bundle", str(bundle), "--yes", str(target)],
            env=dead_proxy_env(), stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, timeout=120)
        assert proc.returncode == 0, proc.stderr

    def _write_blob(self, data):
        digest = sha256_bytes(data)
        blob = self.kit / "oci-layout" / "blobs" / "sha256" / digest
        blob.parent.mkdir(parents=True, exist_ok=True)
        blob.write_bytes(data)
        return f"sha256:{digest}"

    def _pieces(self):
        self.app_digest = self._write_blob(b"app-manifest")
        config_digest = self._write_blob(b"app-config")
        layer_digest = self._write_blob(b"app-layer")
        manifest = (json.dumps({
            "config": {"digest": config_digest},
            "layers": [{"digest": layer_digest}]}, sort_keys=True)
            .encode())
        # Re-key the manifest blob under its content digest: the
        # index must point at sha256(manifest bytes).
        self.app_digest = f"sha256:{sha256_bytes(manifest)}"
        blob = (self.kit / "oci-layout/blobs/sha256" /
                self.app_digest.split(":")[1])
        blob.write_bytes(manifest)
        index = {"schemaVersion": 2, "manifests": [
            {"mediaType": "application/vnd.oci.image.manifest.v1+json",
             "digest": self.app_digest, "size": len(manifest)}]}
        (self.kit / "oci-layout").mkdir(exist_ok=True)
        (self.kit / "oci-layout/index.json").write_text(
            json.dumps(index, indent=2, sort_keys=True) + "\n")
        (self.kit / "oci-layout/oci-layout").write_text(
            '{"imageLayoutVersion": "1.0.0"}\n')
        for sub, name, data in (
                ("cli", "hodei-boards.tar.gz", b"cli-bytes"),
                ("sdk", "hodei-boards-sdk.tgz", b"sdk-bytes"),
                ("charts", "hodei-boards-0.2.0.tgz", b"chart-bytes")):
            path = self.kit / sub / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        desc = self.kit / "descriptors"
        desc.mkdir()
        (desc / "app-manifest.json").write_bytes(manifest)
        sbom = {"spdxVersion": "SPDX-2.3",
                "packages": [{"name": "synthetic"}]}
        (self.kit / "sbom.spdx.json").write_text(
            json.dumps(sbom, indent=2, sort_keys=True) + "\n")
        self.signed_files = {
            "cli": "cli/hodei-boards.tar.gz",
            "sdk": "sdk/hodei-boards-sdk.tgz",
            "chartTarball": "charts/hodei-boards-0.2.0.tgz",
            "appDescriptor": "descriptors/app-manifest.json",
        }

    def _provenances(self):
        prov_dir = self.kit / "provenance"
        prov_dir.mkdir()
        self.signed = {}
        for name, rel in self.signed_files.items():
            prov = {
                "schema": "hodei-boards-provenance/1",
                "artifact": {"name": Path(rel).name,
                             "sha256": sha256_file(self.kit / rel)},
                "issuer": {"identity": ISSUER,
                           "public_key_sha256": self.fingerprint},
            }
            path = prov_dir / f"{name}.json"
            path.write_text(json.dumps(prov, indent=2,
                                       sort_keys=True) + "\n")
            self.sign_blob(path, Path(str(path) + ".bundle.json"))
            self.signed[name] = {
                "file": rel,
                "sha256": sha256_file(self.kit / rel),
                "size_bytes": (self.kit / rel).stat().st_size,
                "provenance": f"provenance/{name}.json",
            }

    def _catalog(self):
        app_digest = self.app_digest
        if self.catalog_digest_delta:
            app_digest = "sha256:" + "0" * 64
        catalog = {
            "schema": "hodei-boards-catalog/1",
            "product": "hodei-boards",
            "version": {"app": "0.1.0", "chart": "0.2.0-rc.1",
                        "sourceSha": "0" * 40},
            "profiles": [{"id": "private"}, {"id": "team"}],
            "support": {"document": "texts/README.md",
                        "scope": "synthetic"},
            "artifacts": {
                "appImage": {"manifest_digest": app_digest},
                "chart": {"manifest_digest": self.app_digest},
                "maintenanceImage": {
                    "manifest_digest": self.app_digest},
                "cli": {"sha256": self.signed["cli"]["sha256"]},
                "sdk": {"sha256": self.signed["sdk"]["sha256"]},
                "chartTarball": {
                    "sha256": self.signed["chartTarball"]["sha256"]},
                "sbom": {"sha256": sha256_file(
                    self.kit / "sbom.spdx.json")},
            },
        }
        (self.kit / "catalog-metadata.json").write_text(
            json.dumps(catalog, indent=2, sort_keys=True) + "\n")

    def _manifest_and_sign(self):
        files = []
        for path in sorted(self.kit.rglob("*")):
            if path.is_file():
                files.append({
                    "path": path.relative_to(self.kit).as_posix(),
                    "sha256": sha256_file(path),
                    "size_bytes": path.stat().st_size})
        manifest = {
            "schema": "hodei-boards-disconnected-kit/1",
            "product": "hodei-boards", "version": "0.1.0",
            "source_sha": "0" * 40,
            "trustRoot": {"issuer": ISSUER,
                          "public_key_sha256": self.fingerprint,
                          "basis": "unit-test"},
            "sbom": {"file": "sbom.spdx.json",
                     "sha256": sha256_file(
                         self.kit / "sbom.spdx.json")},
            "pieces": {
                "chartVersion": "0.2.0-rc.1",
                "oci": {
                    "app": {"manifest_digest": self.app_digest},
                    "chart": {"manifest_digest": self.app_digest},
                    "maintenance": {
                        "manifest_digest": self.app_digest}},
                "signed": self.signed,
            },
            "files": files,
        }
        path = self.kit / "kit-manifest.json"
        path.write_text(json.dumps(manifest, indent=2,
                                   sort_keys=True) + "\n")
        self.sign_blob(path,
                       self.kit / "kit-manifest.json.bundle.json")


def run_verify(kit, expected_fingerprint=None):
    argv = [sys.executable, str(VERIFY), "--kit", str(kit)]
    if expected_fingerprint is not None:
        argv += ["--expected-fingerprint", expected_fingerprint]
    proc = subprocess.run(
        argv,
        env=dead_proxy_env(), stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, text=True, timeout=300)
    return proc.returncode, proc.stdout, proc.stderr


@unittest.skipUnless(COSIGN, "cosign not on PATH")
class VerifyKitTest(unittest.TestCase):
    def make_kit(self, **kw):
        tmp = tempfile.mkdtemp(prefix="hdb306-verifykit-")
        self.addCleanup(shutil.rmtree, tmp, True)
        return KitFactory(Path(tmp), **kw)

    def assertFails(self, kit, reason, expected_fingerprint=None):
        rc, _out, err = run_verify(
            kit, expected_fingerprint=expected_fingerprint)
        self.assertEqual(rc, 1, f"expected FAIL, got rc={rc}: {err}")
        self.assertIn(f"reason={reason}", err)

    def test_positive_dead_proxy(self):
        factory = self.make_kit()
        rc, out, err = run_verify(factory.kit)
        self.assertEqual(rc, 0, out + err)
        self.assertIn("HDB306-KIT-PASS", out)
        self.assertIn("anchor=internal-only", out)

    def test_expected_fingerprint_correct(self):
        factory = self.make_kit()
        rc, out, err = run_verify(
            factory.kit,
            expected_fingerprint=factory.fingerprint)
        self.assertEqual(rc, 0, out + err)
        self.assertIn("anchor=external", out)

    def test_expected_fingerprint_wrong(self):
        factory = self.make_kit()
        self.assertFails(factory.kit,
                         "external-fingerprint-mismatch",
                         expected_fingerprint="0" * 64)

    def test_external_anchor_rejects_substituted_root(self):
        # Goldfish HDB-306: a kit whose ENTIRE root (key pair, pin
        # and signed manifest) was substituted is internally
        # consistent and passes without an anchor; only the
        # externally supplied fingerprint rejects it.
        victim = self.make_kit()
        attacker = self.make_kit()
        self.assertNotEqual(victim.fingerprint, attacker.fingerprint)
        rc, out, err = run_verify(attacker.kit)
        self.assertEqual(rc, 0, out + err)
        self.assertFails(attacker.kit,
                         "external-fingerprint-mismatch",
                         expected_fingerprint=victim.fingerprint)

    def test_tampered_file(self):
        factory = self.make_kit()
        target = factory.kit / "sdk/hodei-boards-sdk.tgz"
        data = bytearray(target.read_bytes())
        data[0] ^= 0xFF
        target.write_bytes(bytes(data))
        self.assertFails(factory.kit, "digest-mismatch")

    def test_missing_piece(self):
        factory = self.make_kit()
        (factory.kit / "sdk/hodei-boards-sdk.tgz").unlink()
        self.assertFails(factory.kit, "piece-missing")

    def test_tampered_manifest_signature(self):
        factory = self.make_kit()
        path = factory.kit / "kit-manifest.json"
        text = path.read_text().replace('"product": "hodei-boards"',
                                        '"product": "hodei-boardx"')
        path.write_text(text)
        self.assertFails(factory.kit, "signature-invalid")

    def test_wrong_trust_root(self):
        factory = self.make_kit()
        other = Path(tempfile.mkdtemp(prefix="hdb306-otherkey-"))
        self.addCleanup(shutil.rmtree, other, True)
        proc = subprocess.run(
            [COSIGN, "generate-key-pair", "--output-key-prefix",
             str(other / "cosign")], env=dead_proxy_env(),
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        shutil.copy2(other / "cosign.pub",
                     factory.kit / "trust-root.pub")
        self.assertFails(factory.kit, "root-fingerprint-mismatch")

    def test_wrong_catalog_digest(self):
        factory = self.make_kit(catalog_digest_delta=True)
        self.assertFails(factory.kit, "catalog-digest-mismatch")

    def test_unlisted_file(self):
        factory = self.make_kit()
        (factory.kit / "extra.txt").write_text("surprise\n")
        self.assertFails(factory.kit, "unlisted-file")

    def test_latest_reference(self):
        # Builder-bug shape: a ':latest' string reaches the catalog
        # and the manifest is (wrongly) resigned over it, so only
        # the no-latest scan can catch it.
        factory = self.make_kit()
        catalog_path = factory.kit / "catalog-metadata.json"
        catalog = json.loads(catalog_path.read_text())
        catalog["support"]["scope"] = "synthetic repo:latest"
        catalog_path.write_text(json.dumps(catalog, indent=2,
                                           sort_keys=True) + "\n")
        manifest_path = factory.kit / "kit-manifest.json"
        manifest = json.loads(manifest_path.read_text())
        for entry in manifest["files"]:
            if entry["path"] == "catalog-metadata.json":
                entry["sha256"] = sha256_file(catalog_path)
                entry["size_bytes"] = catalog_path.stat().st_size
        manifest_path.write_text(json.dumps(manifest, indent=2,
                                            sort_keys=True) + "\n")
        factory.sign_blob(
            manifest_path,
            factory.kit / "kit-manifest.json.bundle.json")
        self.assertFails(factory.kit, "latest-reference")


if __name__ == "__main__":
    unittest.main(verbosity=2)
