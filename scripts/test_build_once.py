#!/usr/bin/env python3
"""Unit tests for the HDB-279 build-once lane (scripts/build_once.py).

Run with: python3 scripts/test_build_once.py

Identity controls are exercised against throwaway git repositories:
a clean tree passes, while a dirty tree, an unknown expected SHA, a
toolchain-pin mismatch and a cache recorded for another Cargo.lock
are each rejected through the real CLI (``--check-only``), never by
calling the gate functions alone.
"""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import build_once as bo

SCRIPT = Path(__file__).resolve().parent / "build_once.py"
TRIPLE = bo.DEFAULT_TARGET


def git(repo, *args):
    proc = subprocess.run(
        ["git", "-C", str(repo), *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise AssertionError(f"git {args} failed: {proc.stderr}")
    return proc.stdout.strip()


class TempRepoMixin(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self._tmp.name)
        git(self.repo, "init", "-q")
        (self.repo / "Cargo.toml").write_text(
            '[package]\nname = "probe"\nversion = "0.1.0"\nedition = "2021"\n\n[workspace]\n'
        )
        (self.repo / "src").mkdir()
        (self.repo / "src" / "lib.rs").write_text("")
        (self.repo / ".gitignore").write_text("/target\n")
        env = dict(os.environ, CARGO_TARGET_DIR=str(self.repo / "target"))
        proc = subprocess.run(
            ["cargo", "generate-lockfile", "--offline"],
            cwd=self.repo,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        git(self.repo, "add", "-A")
        git(
            self.repo,
            "-c", "user.name=probe", "-c", "user.email=probe@example.invalid",
            "commit", "-qm", "chore: probe",
        )
        self.head = git(self.repo, "rev-parse", "HEAD")

    def tearDown(self):
        self._tmp.cleanup()

    def run_cli(self, *extra):
        env = dict(os.environ, CARGO_TARGET_DIR=str(self.repo / "target"))
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--repo", str(self.repo), "--check-only", *extra],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            check=False,
        )

    def commit_extra(self, name, content):
        (self.repo / name).write_text(content)
        git(self.repo, "add", name)
        git(
            self.repo,
            "-c", "user.name=probe", "-c", "user.email=probe@example.invalid",
            "commit", "-qm", f"chore: add {name}",
        )
        self.head = git(self.repo, "rev-parse", "HEAD")


class TestIdentityCli(TempRepoMixin):
    def test_clean_tree_passes_check_only(self):
        proc = self.run_cli()
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("HDB279-PASS check-only", proc.stdout)

    def test_matching_sha_prefix_passes(self):
        proc = self.run_cli("--expect-sha", self.head[:12])
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_unknown_sha_is_rejected(self):
        proc = self.run_cli("--expect-sha", "0" * 40)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=unknown-sha", proc.stderr)

    def test_non_hex_sha_is_rejected(self):
        proc = self.run_cli("--expect-sha", "not-a-sha")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=unknown-sha", proc.stderr)

    def test_dirty_tree_is_rejected(self):
        (self.repo / "Cargo.toml").write_text(
            (self.repo / "Cargo.toml").read_text() + "# dirty\n"
        )
        proc = self.run_cli()
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=dirty-tree", proc.stderr)

    def test_untracked_file_is_rejected(self):
        (self.repo / "stray.txt").write_text("stray\n")
        proc = self.run_cli()
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=dirty-tree", proc.stderr)

    def test_toolchain_pin_mismatch_is_rejected(self):
        self.commit_extra("rust-toolchain.toml", '[toolchain]\nchannel = "1.0.0"\n')
        proc = self.run_cli()
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=toolchain-mismatch", proc.stderr)

    def test_lock_cache_from_other_lock_is_rejected(self):
        target_dir = self.repo / "target"
        marker = bo.marker_path(target_dir, TRIPLE)
        marker.parent.mkdir(parents=True, exist_ok=True)
        marker.write_text("f" * 64 + "\n")
        proc = self.run_cli()
        self.assertEqual(proc.returncode, 1)
        self.assertIn("reason=lock-cache-mismatch", proc.stderr)


class TestLockCache(unittest.TestCase):
    def test_absent_marker_allows_first_build(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.assertIsNone(bo.check_lock_cache(Path(tmp), TRIPLE, "a" * 64))

    def test_matching_marker_allows_reuse(self):
        with tempfile.TemporaryDirectory() as tmp:
            bo.write_lock_marker(Path(tmp), TRIPLE, "a" * 64)
            self.assertIsNone(bo.check_lock_cache(Path(tmp), TRIPLE, "a" * 64))

    def test_foreign_marker_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            bo.write_lock_marker(Path(tmp), TRIPLE, "b" * 64)
            detail = bo.check_lock_cache(Path(tmp), TRIPLE, "a" * 64)
            self.assertIsNotNone(detail)
            self.assertIn("was built for lock", detail)


class TestParsing(unittest.TestCase):
    def test_parse_version_line_clean(self):
        parsed = bo.parse_version_line(
            "hodei-boards 0.1.0 (revision 0123456789ab, profile release)"
        )
        self.assertEqual(
            parsed,
            {"version": "0.1.0", "revision": "0123456789ab", "dirty": False, "profile": "release"},
        )

    def test_parse_version_line_dirty(self):
        parsed = bo.parse_version_line(
            "hodei-boards 0.1.0 (revision 0123456789ab-dirty, profile release)"
        )
        self.assertIsNotNone(parsed)
        self.assertTrue(parsed["dirty"])

    def test_parse_version_line_rejects_foreign_shape(self):
        self.assertIsNone(bo.parse_version_line("hodei-boards 0.1.0"))
        self.assertIsNone(bo.parse_version_line("other-tool 1.0 (revision 0123456789ab, profile release)"))

    def test_max_glibc_ignores_cxx_symbols(self):
        text = (
            "000 memcpy@GLIBC_2.14 (2)\n"
            "000 __libc_start_main@GLIBC_2.34 (3)\n"
            "000 pthread_create@GLIBC_2.39 (4)\n"
            "000 _ZNSt7__cxx11@GLIBCXX_3.4.30 (5)\n"
        )
        self.assertEqual(bo.max_glibc_in_text(text), "2.39")

    def test_max_glibc_absent_returns_none(self):
        self.assertIsNone(bo.max_glibc_in_text("no versioned symbols here"))


class TestMarkerTiming(unittest.TestCase):
    def _facts(self, target_dir):
        return {
            "source_sha": "a" * 40,
            "expect_sha": None,
            "toolchain_pin": None,
            "rustc_release": "1.99.0",
            "cargo_lock_sha256": "b" * 64,
            "target_dir": target_dir,
        }

    def _fake_runner(self, version_line):
        def fake(cmd, cwd=None, env=None):
            if cmd and str(cmd[0]).endswith("hodei-boards"):
                return 0, version_line + "\n", ""
            if cmd and cmd[0] == "cargo":
                return 0, "", ""
            if cmd and cmd[0] == "objdump":
                return 0, "x@GLIBC_2.39\n", ""
            if cmd and cmd[0] == "ldd":
                return 0, "ldd (GNU libc) 2.44\n", ""
            return 0, "", ""

        return fake

    def _plant_binary(self, target_dir):
        release = target_dir / TRIPLE / "release"
        release.mkdir(parents=True)
        (release / "hodei-boards").write_text("fake")

    def test_marker_not_written_when_identity_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            target_dir = Path(tmp)
            self._plant_binary(target_dir)
            dirty = "hodei-boards 0.1.0 (revision aaaaaaaaaaaa-dirty, profile release)"
            with mock.patch.object(bo, "run_command", self._fake_runner(dirty)):
                with self.assertRaises(bo.BuildOnceError) as ctx:
                    bo.build_and_receipt(
                        target_dir, self._facts(target_dir), TRIPLE, target_dir / "r.json"
                    )
            self.assertEqual(ctx.exception.reason, "identity-mismatch")
            self.assertFalse(bo.marker_path(target_dir, TRIPLE).exists())

    def test_marker_written_after_identity_ok(self):
        with tempfile.TemporaryDirectory() as tmp:
            target_dir = Path(tmp)
            self._plant_binary(target_dir)
            clean = "hodei-boards 0.1.0 (revision aaaaaaaaaaaa, profile release)"
            with mock.patch.object(bo, "run_command", self._fake_runner(clean)):
                receipt = bo.build_and_receipt(
                    target_dir, self._facts(target_dir), TRIPLE, target_dir / "r.json"
                )
            self.assertEqual(receipt["glibc_required"], "2.39")
            self.assertEqual(receipt["glibc_required_basis"], "symbol-versions")
            self.assertTrue(bo.marker_path(target_dir, TRIPLE).is_file())

    def test_runtime_probe_shapes_result(self):
        def fake(cmd, cwd=None, env=None, input_data=None):
            if "ldd" in cmd:
                return 0, "ldd (Ubuntu GLIBC 2.39) 2.39\n", ""
            return 0, "hodei-boards 0.1.0 (revision aaaaaaaaaaaa, profile release)\n", ""

        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "hodei-boards"
            binary.write_bytes(b"fake-binary")
            with mock.patch.object(bo.shutil, "which", return_value="podman"), mock.patch.object(
                bo, "run_command", fake
            ):
                probe = bo.runtime_probe(binary, "img:tag")
        self.assertEqual(probe["glibc"], "2.39")
        self.assertEqual(probe["exit_code"], 0)


class TestRealBinary(unittest.TestCase):
    def test_glibc_floor_of_built_binary(self):
        repo = Path(__file__).resolve().parent.parent
        target_dir = bo.resolve_target_dir(repo)
        candidates = [
            target_dir / TRIPLE / "release" / bo.ARTIFACT_NAME,
            target_dir / "release" / bo.ARTIFACT_NAME,
        ]
        binary = next((c for c in candidates if c.is_file()), None)
        if binary is None:
            self.skipTest("no built hodei-boards binary available")
        floor = bo.max_glibc_version(binary)
        self.assertIsNotNone(floor)
        self.assertRegex(floor, r"^\d+\.\d+$")


if __name__ == "__main__":
    unittest.main()
