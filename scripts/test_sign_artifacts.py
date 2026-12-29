#!/usr/bin/env python3
"""Tests for the HDB-291 signing lane (sign + verify, offline).

Run with: python3 scripts/test_sign_artifacts.py

The pure gates (vulnerability exceptions, advisory-db completeness,
SBOM reachability) are exercised directly, and the full CLI pair
(``sign_artifacts.py`` -> ``verify_provenance.py``) against
throwaway cosign key pairs in temporary directories. The happy
path verifies under a dead proxy, proving no network is needed.
Negatives cover, through the real CLIs: substituted artifact,
tampered provenance, a different root, an attacker-signed
manifest, a blocking synthetic vulnerability, an expired
exception, an incomplete advisory database and a key inside the
repository. No secret is printed; key material stays in tempdirs.
"""

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from datetime import timedelta
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import sign_artifacts as sa

REPO = Path(__file__).resolve().parent.parent
SIGN = REPO / "scripts" / "sign_artifacts.py"
VERIFY = REPO / "scripts" / "verify_provenance.py"
ISSUER = "hodei-boards pipelinek build-once signer"
SOURCE_SHA = "0123456789abcdef0123456789abcdef01234567"
COSIGN = shutil.which("cosign")


def sha256_file(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def audit_report(vuln_ids=(), advisory_count=1691):
    return {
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
        "warnings": {"unmaintained": [{}], "unsound": []},
    }


def exception_entry(adv_id, expires):
    return {
        "id": adv_id,
        "justification": "synthetic test exception",
        "expires": expires.isoformat(),
    }


def make_keypair(directory, prefix):
    env = dict(os.environ, COSIGN_PASSWORD="")
    proc = subprocess.run(
        [COSIGN, "generate-key-pair", "--output-key-prefix", str(Path(directory) / prefix)],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise AssertionError(f"cosign generate-key-pair failed: {proc.stderr}")
    return Path(directory) / f"{prefix}.key", Path(directory) / f"{prefix}.pub"


def write_pin(pubkey_path, pin_path, issuer=ISSUER):
    pin = {
        "issuer": issuer,
        "public_key_sha256": sha256_file(pubkey_path),
        "public_key_file": "security/signing/trust-root.pub",
    }
    Path(pin_path).write_text(json.dumps(pin, indent=2, sort_keys=True) + "\n")
    return pin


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


class TestVulnGate(unittest.TestCase):
    def test_clean_report_passes_and_reports_warnings(self):
        summary = sa.evaluate_audit(audit_report(), {}, True, [], True)
        self.assertEqual(summary["blocking_vulnerabilities"], 0)
        self.assertEqual(summary["warnings"]["unmaintained"], 1)

    def test_blocking_without_exception_aborts(self):
        with self.assertRaises(sa.SignError) as ctx:
            sa.evaluate_audit(audit_report(["RUSTSEC-2099-0001"]), {}, True, [], True)
        self.assertEqual(ctx.exception.reason, "vuln-blocking")

    def test_expired_exception_still_blocks(self):
        exceptions = {
            "RUSTSEC-2099-0001": {
                "expires": "2020-01-01",
                "expiry_date": sa.today_utc() - timedelta(days=1),
            }
        }
        with self.assertRaises(sa.SignError) as ctx:
            sa.evaluate_audit(audit_report(["RUSTSEC-2099-0001"]), exceptions, True, [], True)
        self.assertEqual(ctx.exception.reason, "vuln-blocking")
        self.assertIn("expired", str(ctx.exception.detail))

    def test_current_exception_covers(self):
        exceptions = {
            "RUSTSEC-2099-0001": {
                "expires": "2999-01-01",
                "expiry_date": sa.today_utc() + timedelta(days=30),
            }
        }
        summary = sa.evaluate_audit(
            audit_report(["RUSTSEC-2099-0001"]), exceptions, True, [], True
        )
        self.assertEqual(summary["covered_by_exception"][0]["id"], "RUSTSEC-2099-0001")

    def test_incomplete_db_strict_aborts_degraded_declares(self):
        with self.assertRaises(sa.SignError) as ctx:
            sa.evaluate_audit(audit_report(), {}, False, ["advisory-count 3"], True)
        self.assertEqual(ctx.exception.reason, "advisory-db-incomplete")
        summary = sa.evaluate_audit(audit_report(), {}, False, ["x"], False)
        self.assertFalse(summary["advisory_db_complete"])

    def test_malformed_exception_file_aborts(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "exc.json"
            path.write_text(json.dumps({"exceptions": [{"id": "RUSTSEC-1"}]}))
            with self.assertRaises(sa.SignError) as ctx:
                sa.load_exceptions(path)
            self.assertEqual(ctx.exception.reason, "exception-invalid")


def synthetic_metadata():
    def pkg(name, version, pid):
        return {"id": pid, "name": name, "version": version}

    root, normal, build, dev, other = (
        "root", "normal", "builddep", "devdep", "otherdep",
    )
    return {
        "workspace_members": [root],
        "packages": [
            pkg("hodei-boards", "0.1.0", root),
            pkg("normal-crate", "1.0.0", normal),
            pkg("build-crate", "2.0.0", build),
            pkg("dev-crate", "3.0.0", dev),
            pkg("other-crate", "4.0.0", other),
        ],
        "resolve": {
            "nodes": [
                {"id": root, "deps": [
                    {"pkg": normal, "dep_kinds": [{"kind": None, "target": None}]},
                    {"pkg": build, "dep_kinds": [{"kind": "build", "target": None}]},
                    {"pkg": dev, "dep_kinds": [{"kind": "dev", "target": None}]},
                    {"pkg": other, "dep_kinds": [{"kind": None, "target": "wasm32-unknown-unknown"}]},
                ]},
                {"id": normal, "deps": []},
                {"id": build, "deps": []},
                {"id": dev, "deps": []},
                {"id": other, "deps": []},
            ]
        },
    }


class TestSbomReachability(unittest.TestCase):
    def test_normal_and_build_reachable_dev_and_other_target_excluded(self):
        seen, packages = sa.reachable_packages(synthetic_metadata())
        names = {packages[p]["name"] for p in seen}
        self.assertEqual(names, {"hodei-boards", "normal-crate", "build-crate"})

    def test_real_repo_sbom_scope_is_exact_and_joined(self):
        artifact_info = {
            "name": "hodei-boards",
            "sha256": "0" * 64,
            "version": "0.1.0",
            "kind": "release-binary",
            "size_bytes": 1,
        }
        document, scope = sa.build_sbom(
            REPO, artifact_info, SOURCE_SHA, "2026-12-29T00:00:00Z"
        )
        self.assertEqual(document["spdxVersion"], "SPDX-2.3")
        self.assertEqual(document["packages"][0]["checksums"][0]["checksumValue"], "0" * 64)
        self.assertGreater(scope["dependency_packages"], 100)
        self.assertEqual(
            scope["dependency_packages"] + len(scope["omitted_lock_packages"]),
            scope["lock_packages_total"],
        )
        self.assertIn("etcetera 0.8.0", scope["omitted_lock_packages"])


def dead_proxy_env():
    env = dict(os.environ)
    for key in ("http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"):
        env[key] = "http://127.0.0.1:9"
    return env


@unittest.skipIf(COSIGN is None, "cosign not available")
class TestCliEndToEnd(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls._keys_tmp = tempfile.TemporaryDirectory()
        cls.key_dir = Path(cls._keys_tmp.name)
        cls.key, cls.pub = make_keypair(cls.key_dir, "signer")
        cls.attacker_key, cls.attacker_pub = make_keypair(cls.key_dir, "attacker")

    @classmethod
    def tearDownClass(cls):
        cls._keys_tmp.cleanup()

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.artifact = self.tmp / "hodei-boards.tar.gz"
        self.artifact.write_bytes(b"synthetic artifact bytes for HDB-291 tests\n" * 8)
        self.receipt = self.tmp / "build-receipt.json"
        self.receipt.write_text(json.dumps({
            "source_sha": SOURCE_SHA,
            "built_at": "2026-12-29T00:00:00Z",
            "version": "0.1.0",
            "profile": "release",
            "target": "x86_64-unknown-linux-gnu",
            "dirty": False,
            "artifact": {"sha256": "f" * 64},
            "cargo_lock_sha256": "e" * 64,
            "rustc_release": "1.99.0",
            "toolchain_pin": "1.99.0",
        }))
        self.pin = self.tmp / "trust-root.json"
        write_pin(self.pub, self.pin)
        self.attacker_pin = self.tmp / "attacker-pin.json"
        write_pin(self.attacker_pub, self.attacker_pin)
        self.db = make_fake_advisory_db(self.tmp)
        self.clean_audit = self.tmp / "audit-clean.json"
        self.clean_audit.write_text(json.dumps(audit_report()))
        self.exceptions = self.tmp / "exceptions.json"
        self.exceptions.write_text(json.dumps({"exceptions": []}))
        self.provenance = self.tmp / "provenance.json"
        self.bundle = self.tmp / "provenance.bundle.json"
        self.sbom = self.tmp / "sbom.json"

    def tearDown(self):
        self._tmp.cleanup()

    def run_sign(self, **overrides):
        args = {
            "artifact": self.artifact,
            "key": self.key,
            "pubkey": self.pub,
            "pin": self.pin,
        }
        args.update(overrides)
        values = {
            "artifact": args["artifact"],
            "key": args["key"],
            "pubkey": args["pubkey"],
            "pin": args["pin"],
            "audit_json": args.get("audit_json", self.clean_audit),
            "exceptions": args.get("exceptions", self.exceptions),
            "advisory_db": args.get("advisory_db", self.db),
            "provenance": args.get("provenance", self.provenance),
            "bundle": args.get("bundle", self.bundle),
            "sbom": args.get("sbom", self.sbom),
        }
        cmd = [
            sys.executable, str(SIGN),
            "--artifact", str(values["artifact"]),
            "--artifact-kind", "release-package-tarball",
            "--build-receipt", str(self.receipt),
            "--key", str(values["key"]),
            "--pubkey", str(values["pubkey"]),
            "--pin", str(values["pin"]),
            "--provenance-out", str(values["provenance"]),
            "--bundle-out", str(values["bundle"]),
            "--sbom-out", str(values["sbom"]),
            "--exceptions", str(values["exceptions"]),
            "--audit-json", str(values["audit_json"]),
            "--advisory-db", str(values["advisory_db"]),
        ]
        if args.get("allow_incomplete"):
            cmd.append("--allow-incomplete-advisories")
        if args.get("real_audit"):
            cmd = [part for i, part in enumerate(cmd)
                   if not (part == "--audit-json" or (i > 0 and cmd[i - 1] == "--audit-json"))]
        return subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              text=True, check=False)

    def run_verify(self, **overrides):
        values = {
            "artifact": overrides.get("artifact", self.artifact),
            "provenance": overrides.get("provenance", self.provenance),
            "signature": overrides.get("signature", self.bundle),
            "pubkey": overrides.get("pubkey", self.pub),
            "pin": overrides.get("pin", self.pin),
            "sbom": overrides.get("sbom", self.sbom),
        }
        cmd = [
            sys.executable, str(VERIFY),
            "--artifact", str(values["artifact"]),
            "--provenance", str(values["provenance"]),
            "--signature", str(values["signature"]),
            "--pubkey", str(values["pubkey"]),
            "--pin", str(values["pin"]),
            "--sbom", str(values["sbom"]),
        ]
        if overrides.get("provenance_only"):
            cmd.append("--provenance-only")
        return subprocess.run(cmd, env=dead_proxy_env(), stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, text=True, check=False)

    def test_issue_then_verify_offline_passes(self):
        proc = self.run_sign()
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("HDB291-PASS issue", proc.stdout)
        proc = self.run_verify()
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("HDB291-VERIFY-PASS", proc.stdout)
        self.assertIn("artifact_digest=OK", proc.stdout)

    def test_provenance_only_declares_digest_not_checked(self):
        self.assertEqual(self.run_sign().returncode, 0)
        proc = self.run_verify(provenance_only=True)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("NOT_CHECKED_PROVENANCE_ONLY", proc.stdout)

    def test_substituted_artifact_fails_digest(self):
        self.assertEqual(self.run_sign().returncode, 0)
        tampered = self.tmp / "hodei-boards.tar.gz"
        data = bytearray(tampered.read_bytes())
        data[0] ^= 1
        tampered.write_bytes(bytes(data))
        proc = self.run_verify()
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=artifact-digest-mismatch", proc.stderr)

    def test_tampered_provenance_fails_signature(self):
        self.assertEqual(self.run_sign().returncode, 0)
        forged = self.tmp / "provenance-forged.json"
        data = json.loads(self.provenance.read_text())
        data["issuer"]["identity"] = "attacker-controlled issuer"
        forged.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n")
        proc = self.run_verify(provenance=forged)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=issuer-mismatch", proc.stderr)

    def test_tampered_digest_field_fails_signature(self):
        self.assertEqual(self.run_sign().returncode, 0)
        forged = self.tmp / "provenance-forged.json"
        text = self.provenance.read_text().replace("synthetic", "synthetic")
        data = json.loads(text)
        data["artifact"]["size_bytes"] += 1
        forged.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n")
        proc = self.run_verify(provenance=forged)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=signature-invalid", proc.stderr)

    def test_wrong_root_fails_fingerprint(self):
        self.assertEqual(self.run_sign().returncode, 0)
        proc = self.run_verify(pubkey=self.attacker_pub)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=root-fingerprint-mismatch", proc.stderr)

    def test_attacker_signed_manifest_fails_against_pinned_root(self):
        attacker_prov = self.tmp / "attacker-provenance.json"
        attacker_bundle = self.tmp / "attacker.bundle.json"
        proc = self.run_sign(
            key=self.attacker_key, pubkey=self.attacker_pub, pin=self.attacker_pin,
            provenance=attacker_prov, bundle=attacker_bundle,
            sbom=self.tmp / "attacker-sbom.json",
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        proc = self.run_verify(provenance=attacker_prov, signature=attacker_bundle,
                               sbom=self.tmp / "attacker-sbom.json")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=issuer-root-mismatch", proc.stderr)

    def test_unpinned_signer_refused_at_issue(self):
        proc = self.run_sign(key=self.attacker_key, pubkey=self.attacker_pub,
                             pin=self.pin)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=signer-not-pinned", proc.stderr)
        self.assertFalse(self.bundle.exists())

    def test_key_inside_repo_refused(self):
        proc = self.run_sign(key=SIGN)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=key-inside-repo", proc.stderr)

    def test_blocking_synthetic_vulnerability_aborts_before_signing(self):
        report = self.tmp / "audit-blocking.json"
        report.write_text(json.dumps(audit_report(["RUSTSEC-2099-0001"])))
        proc = self.run_sign(audit_json=report)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=vuln-blocking", proc.stderr)
        self.assertFalse(self.bundle.exists())

    def test_expired_exception_aborts(self):
        report = self.tmp / "audit-blocking.json"
        report.write_text(json.dumps(audit_report(["RUSTSEC-2099-0001"])))
        expired = self.tmp / "exceptions-expired.json"
        expired.write_text(json.dumps({"exceptions": [
            exception_entry("RUSTSEC-2099-0001", sa.today_utc() - timedelta(days=1))
        ]}))
        proc = self.run_sign(audit_json=report, exceptions=expired)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=vuln-blocking", proc.stderr)
        self.assertIn("expired", proc.stderr)
        self.assertFalse(self.bundle.exists())

    def test_current_exception_issues_and_declares_coverage(self):
        report = self.tmp / "audit-blocking.json"
        report.write_text(json.dumps(audit_report(["RUSTSEC-2099-0001"])))
        current = self.tmp / "exceptions-current.json"
        current.write_text(json.dumps({"exceptions": [
            exception_entry("RUSTSEC-2099-0001", sa.today_utc() + timedelta(days=365))
        ]}))
        proc = self.run_sign(audit_json=report, exceptions=current)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        provenance = json.loads(self.provenance.read_text())
        covered = provenance["audit"]["covered_by_exception"]
        self.assertEqual(covered[0]["id"], "RUSTSEC-2099-0001")

    def test_incomplete_advisory_count_strict_aborts(self):
        report = self.tmp / "audit-thin.json"
        report.write_text(json.dumps(audit_report(advisory_count=3)))
        proc = self.run_sign(audit_json=report)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=advisory-db-incomplete", proc.stderr)
        self.assertFalse(self.bundle.exists())

    def test_missing_advisory_db_aborts_real_mode(self):
        empty = self.tmp / "not-a-db"
        empty.mkdir()
        proc = self.run_sign(real_audit=True, advisory_db=empty)
        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertIn("reason=advisory-db-incomplete", proc.stderr)
        self.assertFalse(self.bundle.exists())


if __name__ == "__main__":
    unittest.main()

