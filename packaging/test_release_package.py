#!/usr/bin/env python3
"""Tests for the HDB-283 release package lane (packaging/).

Run with: python3 packaging/test_release_package.py

A stub binary and a fake build-once receipt drive the real
``make_package.py`` and the real ``packaging/install.sh`` /
``rollback.sh`` / ``uninstall.sh`` CLIs: happy-path install into a
clean prefix, byte-altered and wrong-platform negatives that must
fail before touching the prefix, switch to a second version,
rollback to N-1 without reinstalling, idempotent reinstall, tarball
install, and uninstall preserving user projects.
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
MAKE_PACKAGE = REPO / "packaging" / "make_package.py"
INSTALL = REPO / "packaging" / "install.sh"
ROLLBACK = REPO / "packaging" / "rollback.sh"
UNINSTALL = REPO / "packaging" / "uninstall.sh"
VERSION = "0.1.0"
REV1 = "aaaa11112222"
REV2 = "bbbb33334444"


def sha256_file(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def stub_binary(directory, revision):
    path = Path(directory) / f"hodei-boards-{revision}"
    path.write_text(
        "#!/bin/sh\n"
        'if [ "$1" = "--version" ]; then\n'
        f'  echo "hodei-boards {VERSION} (revision {revision}, profile release)"\n'
        "  exit 0\n"
        "fi\n"
        'echo "stub hodei-boards $@"\n'
        "exit 0\n",
        encoding="utf-8",
    )
    path.chmod(0o755)
    return path


def fake_receipt(binary, revision):
    return {
        "task": "HDB-279",
        "source_sha": revision + "0" * 28,
        "version": VERSION,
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


def run(cmd, env_extra=None, cwd=None):
    env = dict(os.environ)
    env.pop("HDB283_SIMULATE_TARGET", None)
    env.pop("HDB283_SIMULATE_GLIBC", None)
    if env_extra:
        env.update(env_extra)
    return subprocess.run(
        cmd, capture_output=True, text=True, timeout=120, env=env, cwd=cwd, check=False
    )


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


class ReleasePackageTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.work = Path(self._tmp.name)
        self.bin1 = stub_binary(self.work, REV1)
        self.receipt1 = self._write_receipt("receipt1.json", self.bin1, REV1)
        self.bin2 = stub_binary(self.work, REV2)
        self.receipt2 = self._write_receipt("receipt2.json", self.bin2, REV2)
        self.pkg1 = self._make_package("pkg1", self.bin1, self.receipt1)
        self.pkg2 = self._make_package("pkg2", self.bin2, self.receipt2)
        self.label1 = f"{VERSION}-{REV1}"
        self.label2 = f"{VERSION}-{REV2}"

    def tearDown(self):
        self._tmp.cleanup()

    def _write_receipt(self, name, binary, revision):
        path = self.work / name
        path.write_text(json.dumps(fake_receipt(binary, revision), indent=2) + "\n")
        return path

    def _make_package(self, name, binary, receipt, tarball=False):
        out = self.work / name
        cmd = [
            sys.executable, str(MAKE_PACKAGE), "--repo", str(REPO),
            "--binary", str(binary), "--receipt", str(receipt), "--out", str(out),
        ]
        if tarball:
            cmd += ["--tarball", str(self.work / f"{name}.tar.gz")]
        proc = run(cmd)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("HDB283-PASS package", proc.stdout)
        return out

    def install(self, package, prefix, env_extra=None):
        return run(["sh", str(INSTALL), str(package), str(prefix)], env_extra=env_extra)

    def installed_version(self, prefix):
        proc = run([str(Path(prefix) / "bin" / "hodei-boards"), "--version"])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return proc.stdout.strip()

    def test_happy_install_clean_prefix(self):
        prefix = self.work / "prefix"
        proc = self.install(self.pkg1, prefix)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(os.readlink(prefix / "current"), f"versions/{self.label1}")
        self.assertIn(REV1, self.installed_version(prefix))
        version_dir = prefix / "versions" / self.label1
        for rel in [
            "bin/hodei-boards",
            "build-receipt.json",
            "package-manifest.json",
            "share/hodei-boards/web/index.html",
            "share/hodei-boards/completions/hodei-boards.bash",
            "share/hodei-boards/completions/_hodei-boards",
            "share/hodei-boards/legal/LICENSE",
            "share/hodei-boards/legal/NOTICE-web.md",
            "share/hodei-boards/utilities/backup.sh",
            "share/hodei-boards/utilities/uninstall.sh",
            "share/hodei-boards/utilities/rollback.sh",
        ]:
            self.assertTrue((version_dir / rel).is_file(), rel)

    def test_tampered_file_fails_before_touching_prefix(self):
        bad = self.work / "pkg-bad"
        shutil.copytree(self.pkg1, bad)
        target = bad / "share/hodei-boards/completions/hodei-boards.bash"
        data = bytearray(target.read_bytes())
        data[0] ^= 0xFF
        target.write_bytes(bytes(data))
        prefix = self.work / "prefix-never"
        proc = self.install(bad, prefix)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("HDB283-FAIL", proc.stderr)
        self.assertFalse(prefix.exists())

    def test_tampered_update_leaves_current_installation_intact(self):
        prefix = self.work / "prefix-live"
        self.assertEqual(self.install(self.pkg1, prefix).returncode, 0)
        before = snapshot(prefix)
        bad = self.work / "pkg2-bad"
        shutil.copytree(self.pkg2, bad)
        target = bad / "bin/hodei-boards"
        data = bytearray(target.read_bytes())
        data[-2] ^= 0xFF
        target.write_bytes(bytes(data))
        proc = self.install(bad, prefix)
        self.assertNotEqual(proc.returncode, 0)
        self.assertEqual(snapshot(prefix), before)
        self.assertEqual(os.readlink(prefix / "current"), f"versions/{self.label1}")

    def test_wrong_platform_fails_before_touching_prefix(self):
        prefix = self.work / "prefix-foreign"
        proc = self.install(
            self.pkg1, prefix, env_extra={"HDB283_SIMULATE_TARGET": "aarch64-unknown-linux-gnu"}
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("platform-mismatch", proc.stderr)
        self.assertFalse(prefix.exists())

    def test_old_glibc_fails_before_touching_prefix(self):
        prefix = self.work / "prefix-oldglibc"
        proc = self.install(
            self.pkg1, prefix, env_extra={"HDB283_SIMULATE_GLIBC": "2.36"}
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("glibc-too-old", proc.stderr)
        self.assertFalse(prefix.exists())

    def test_receipt_mismatch_fails_before_touching_prefix(self):
        bad = self.work / "pkg-badreceipt"
        shutil.copytree(self.pkg1, bad)
        receipt = json.loads((bad / "build-receipt.json").read_text())
        receipt["artifact"]["sha256"] = "f" * 64
        (bad / "build-receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")
        prefix = self.work / "prefix-badreceipt"
        proc = self.install(bad, prefix)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("HDB283-FAIL", proc.stderr)
        self.assertFalse(prefix.exists())

    def test_second_version_and_rollback_without_reinstall(self):
        prefix = self.work / "prefix-switch"
        self.assertEqual(self.install(self.pkg1, prefix).returncode, 0)
        self.assertEqual(self.install(self.pkg2, prefix).returncode, 0)
        self.assertEqual(os.readlink(prefix / "current"), f"versions/{self.label2}")
        self.assertIn(REV2, self.installed_version(prefix))
        proc = run(["sh", str(ROLLBACK), str(prefix), self.label1])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(os.readlink(prefix / "current"), f"versions/{self.label1}")
        self.assertIn(REV1, self.installed_version(prefix))
        bad = run(["sh", str(ROLLBACK), str(prefix), f"{VERSION}-ffffffffffff"])
        self.assertNotEqual(bad.returncode, 0)
        self.assertEqual(os.readlink(prefix / "current"), f"versions/{self.label1}")

    def test_reinstall_same_package_is_idempotent(self):
        prefix = self.work / "prefix-twice"
        first = self.install(self.pkg1, prefix)
        second = self.install(self.pkg1, prefix)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertIn(REV1, self.installed_version(prefix))

    def test_tarball_install(self):
        self._make_package("pkg-tar", self.bin1, self.receipt1, tarball=True)
        prefix = self.work / "prefix-tar"
        proc = self.install(self.work / "pkg-tar.tar.gz", prefix)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn(REV1, self.installed_version(prefix))

    def test_uninstall_preserves_user_projects(self):
        prefix = self.work / "prefix-uninstall"
        self.assertEqual(self.install(self.pkg1, prefix).returncode, 0)
        sentinel = self.work / "sentinel-project"
        (sentinel / "backlog").mkdir(parents=True)
        (sentinel / "backlog" / "config.yml").write_text("project_name: sentinel\n")
        (sentinel / "SENTINEL.txt").write_text("do not delete\n")
        (prefix / "keep-me.txt").write_text("stray in prefix\n")
        before = snapshot(sentinel)
        proc = run(["sh", str(UNINSTALL), str(prefix)])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(snapshot(sentinel), before)
        self.assertEqual((prefix / "keep-me.txt").read_text(), "stray in prefix\n")
        self.assertFalse((prefix / "versions").exists())
        self.assertFalse((prefix / "current").exists() or (prefix / "current").is_symlink())

    def test_installer_enforces_manifest_anchor_before_touching_prefix(self):
        wrong_prefix = self.work / "prefix-anchor-wrong"
        proc = run(
            ["sh", str(INSTALL), str(self.pkg1), str(wrong_prefix)],
            env_extra={"HDB421_EXPECTED_MANIFEST_SHA256": "f" * 64},
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("HDB421-FAIL reason=trusted-anchor-mismatch", proc.stderr)
        self.assertFalse(wrong_prefix.exists())

        manifest_sha = sha256_file(self.pkg1 / "package-manifest.json")
        ok_prefix = self.work / "prefix-anchor-ok"
        proc = run(
            ["sh", str(INSTALL), str(self.pkg1), str(ok_prefix)],
            env_extra={"HDB421_EXPECTED_MANIFEST_SHA256": manifest_sha},
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(os.readlink(ok_prefix / "current"), f"versions/{self.label1}")

    def test_make_package_rejects_binary_receipt_mismatch(self):
        receipt = fake_receipt(self.bin1, REV1)
        receipt["artifact"]["sha256"] = "0" * 64
        bad_receipt = self.work / "receipt-wrong.json"
        bad_receipt.write_text(json.dumps(receipt, indent=2) + "\n")
        proc = run([
            sys.executable, str(MAKE_PACKAGE), "--repo", str(REPO),
            "--binary", str(self.bin1), "--receipt", str(bad_receipt),
            "--out", str(self.work / "pkg-never"),
        ])
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("binary-receipt-mismatch", proc.stderr)
        self.assertFalse((self.work / "pkg-never").exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
