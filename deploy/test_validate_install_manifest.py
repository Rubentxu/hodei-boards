#!/usr/bin/env python3
"""Tests for deploy/validate_install_manifest.py (HDB-275).

Run: python3 -m unittest deploy.test_validate_install_manifest
The fixture repo is synthetic; the real-run crossing against a built
binary and the live API is exercised by the evidence receipt.
"""

import copy
import importlib.util
import json
import stat
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location(
    "validate_install_manifest", HERE / "validate_install_manifest.py")
VALIDATOR = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(VALIDATOR)

EXPECTED = "0123456789abcdef0123456789abcdef01234567"
VERSION = "0.1.0"
BASELINE_CAPS = {
    "browserApi": True,
    "embeddedClient": True,
    "mcpStdio": True,
    "hostedHttpServer": False,
    "hostedPostgresServer": False,
    "operator": False,
}


def stub_binary(directory: Path, revision: str, discover_ok: bool = True) -> Path:
    path = directory / "hodei-boards"
    discover_branch = ""
    if discover_ok:
        discover_branch = (
            'if [ "$1" = "capabilities" ]; then\n'
            '  echo \'{"schemaVersion":1,"profile":"local","versionStatus":"supported",'
            f'"revision":"{EXPECTED[:12]}",'
            '"count":1,"capabilities":[{"id":"task.view"}]}\'\n'
            "  exit 0\n"
            "fi\n"
        )
    path.write_text(
        "#!/bin/sh\n"
        'if [ "$1" = "--version" ]; then\n'
        f'  echo "hodei-boards {VERSION} (revision {revision}, profile release)"\n'
        "  exit 0\n"
        "fi\n"
        + discover_branch
        + "exit 1\n",
        encoding="utf-8",
    )
    path.chmod(path.stat().st_mode | stat.S_IEXEC)
    return path


def fixture_manifest(root: Path) -> dict:
    def artifact(kind, descriptor):
        return {"kind": kind, "descriptor": descriptor,
                "sha256": VALIDATOR.compute_digest(root / descriptor)}

    def profile(pid, channel, destination, network, required, optional, artifacts):
        return {"id": pid, "channel": channel, "version": VERSION,
                "destination": {"kind": destination[0], "installer": destination[1]},
                "networkRequirement": network,
                "requiredCapabilities": required,
                "optionalCapabilities": optional, "artifacts": artifacts}

    chart = artifact("helm-chart", "deploy/helm/hodei-boards")
    image = artifact("oci-image", "deploy/oci/Dockerfile.runtime")
    return {
        "manifestVersion": 2,
        "product": "hodei-boards",
        "version": VERSION,
        "discoverySchemaVersion": 1,
        "profile": "partial",
        "fullParityClaimed": False,
        "capabilities": dict(BASELINE_CAPS),
        "requires": {"artifacts": False, "factory": False, "graph": False},
        "profiles": [
            profile("local", "candidate", ("local-prefix", "packaging/install.sh"),
                    "none", ["browserApi", "embeddedClient", "mcpStdio"], [],
                    [artifact("binary", "packaging/install.sh")]),
            profile("private", "candidate",
                    ("kubernetes-private", "deploy/helm/hodei-boards"),
                    "cluster-internal", ["browserApi", "embeddedClient"],
                    ["operator"], [chart, image]),
            profile("team", "dev", ("kubernetes-team", "deploy/helm/hodei-boards"),
                    "public-tls",
                    ["browserApi", "embeddedClient", "hostedHttpServer",
                     "hostedPostgresServer"], ["operator"], [chart, image]),
        ],
    }


class ValidateInstallManifestTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        (self.root / "packaging").mkdir()
        (self.root / "packaging" / "install.sh").write_text("#!/bin/sh\n", encoding="utf-8")
        chart_dir = self.root / "deploy" / "helm" / "hodei-boards"
        chart_dir.mkdir(parents=True)
        (chart_dir / "Chart.yaml").write_text(
            f'version: {VERSION}\nappVersion: "{VERSION}"\n', encoding="utf-8")
        (self.root / "deploy" / "oci").mkdir(parents=True)
        (self.root / "deploy" / "oci" / "Dockerfile.runtime").write_text(
            "FROM scratch\n", encoding="utf-8")
        (self.root / "Cargo.toml").write_text(
            f'[workspace.package]\nversion = "{VERSION}"\n', encoding="utf-8")
        self.manifest = fixture_manifest(self.root)
        self.binary = stub_binary(self.root, EXPECTED[:12])
        self.served = {
            "version": VERSION,
            "revision": EXPECTED[:12],
            "servingProfile": "local",
            "capabilities": dict(BASELINE_CAPS),
            "requires": {"artifacts": False, "factory": False, "graph": False},
        }

    def tearDown(self):
        self.tmp.cleanup()

    def run_validate(self, manifest=None, binary="stub", served="served",
                     discover_doc=None):
        path = self.root / "manifest.json"
        path.write_text(json.dumps(manifest or self.manifest), encoding="utf-8")
        return VALIDATOR.validate(
            path, self.root,
            binary=self.binary if binary == "stub" else binary,
            capabilities=self.served if served == "served" else served,
            discover_doc=discover_doc,
            expect_revision=EXPECTED)

    def test_positive_crossing_passes(self):
        report = self.run_validate()
        self.assertEqual(report["verdict"], "PASS", report["errors"])
        self.assertEqual(report["revision"]["binary"], EXPECTED[:12])
        self.assertEqual(report["discover"]["schemaVersion"], 1)

    def test_missing_capability_blocks_stable(self):
        manifest = copy.deepcopy(self.manifest)
        manifest["profiles"][0]["channel"] = "stable"
        manifest["profiles"][0]["requiredCapabilities"].append("hostedHttpServer")
        report = self.run_validate(manifest)
        self.assertEqual(report["verdict"], "FAIL")
        self.assertTrue(any("stable-blocked local" in e and "hostedHttpServer" in e
                            for e in report["errors"]), report["errors"])

    def test_unknown_revision_blocks_stable(self):
        manifest = copy.deepcopy(self.manifest)
        manifest["profiles"][0]["channel"] = "stable"
        unknown_binary = stub_binary(self.root, "unknown")
        served = dict(self.served, revision="unknown")
        report = self.run_validate(manifest, binary=unknown_binary, served=served)
        self.assertEqual(report["verdict"], "FAIL")
        self.assertTrue(any("stable-blocked local" in e and "revision" in e
                            for e in report["errors"]), report["errors"])

    def discover_doc(self, revision=EXPECTED[:12]):
        doc = {"schemaVersion": 1, "profile": "local",
               "versionStatus": "supported", "count": 1,
               "capabilities": [{"id": "task.view"}]}
        if revision is not None:
            doc["revision"] = revision
        return doc

    def test_discover_without_revision_fails(self):
        report = self.run_validate(discover_doc=self.discover_doc(None))
        self.assertEqual(report["verdict"], "FAIL")
        self.assertTrue(any("carries no revision" in e for e in report["errors"]),
                        report["errors"])

    def test_discover_with_wrong_revision_fails(self):
        report = self.run_validate(discover_doc=self.discover_doc("000000000000"))
        self.assertEqual(report["verdict"], "FAIL")
        self.assertTrue(any("discover revision" in e for e in report["errors"]),
                        report["errors"])

    def test_empty_required_capabilities_fails(self):
        manifest = copy.deepcopy(self.manifest)
        manifest["profiles"][0]["requiredCapabilities"] = []
        report = self.run_validate(manifest)
        self.assertEqual(report["verdict"], "FAIL")
        self.assertTrue(any("requiredCapabilities must be non-empty" in e
                            for e in report["errors"]), report["errors"])

    def test_artifact_kind_not_allowed_for_destination_fails(self):
        manifest = copy.deepcopy(self.manifest)
        manifest["profiles"][0]["artifacts"][0]["kind"] = "helm-chart"
        report = self.run_validate(manifest)
        self.assertEqual(report["verdict"], "FAIL")
        self.assertTrue(any("not allowed for this profile destination" in e
                            for e in report["errors"]), report["errors"])

    def test_stable_without_binary_or_external_caps_is_blocked(self):
        manifest = copy.deepcopy(self.manifest)
        manifest["profiles"][0]["channel"] = "stable"
        report = self.run_validate(manifest, binary=None, served=None)
        self.assertEqual(report["verdict"], "FAIL")
        self.assertTrue(any("no bare PASS" in e for e in report["errors"]),
                        report["errors"])

    def test_discover_unobtainable_with_binary_fails(self):
        broken = stub_binary(self.root, EXPECTED[:12], discover_ok=False)
        report = self.run_validate(binary=broken)
        self.assertEqual(report["verdict"], "FAIL")
        self.assertTrue(any("discover document could not be obtained" in e
                            for e in report["errors"]), report["errors"])

    def test_api_without_revision_fails(self):
        served = dict(self.served)
        del served["revision"]
        report = self.run_validate(served=served)
        self.assertEqual(report["verdict"], "FAIL")
        self.assertTrue(any("capabilities document carries no revision" in e
                            for e in report["errors"]), report["errors"])

    def test_stable_with_binary_but_baseline_caps_is_blocked(self):
        manifest = copy.deepcopy(self.manifest)
        manifest["profiles"][0]["channel"] = "stable"
        report = self.run_validate(manifest, served=None)
        self.assertEqual(report["verdict"], "FAIL")
        self.assertTrue(any("stable-blocked local" in e
                            and "external capabilities document" in e
                            for e in report["errors"]), report["errors"])

    def test_tampered_artifact_digest_fails(self):
        (self.root / "deploy" / "oci" / "Dockerfile.runtime").write_text(
            "FROM tampered\n", encoding="utf-8")
        report = self.run_validate()
        self.assertEqual(report["verdict"], "FAIL")
        self.assertTrue(any("sha256 mismatch" in e for e in report["errors"]),
                        report["errors"])


if __name__ == "__main__":
    unittest.main()
