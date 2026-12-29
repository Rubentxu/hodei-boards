#!/usr/bin/env python3
"""Unit tests for the HDB-284 npm tarball lane (scripts/npm_pack_check.py).

Run with: python3 scripts/test_npm_pack_check.py

Pure controls (engines ranges, secret/absolute-path scanning,
forbidden members, manifest readiness) are exercised directly;
the full pack/install/compile journey runs through
``npm_pack_check.py`` itself as the reproducible command.
"""

import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import npm_pack_check as npc

REPO = Path(__file__).resolve().parent.parent
SDK = REPO / npc.SDK_REL


class EnginesRangeTest(unittest.TestCase):
    def test_pinned_range_accepts_node_24_21(self):
        self.assertTrue(npc.satisfies_range((24, 21, 0), ">=24.21.0 <25.0.0"))
        self.assertTrue(npc.satisfies_range((24, 99, 1), ">=24.21.0 <25.0.0"))

    def test_pinned_range_rejects_drift(self):
        self.assertFalse(npc.satisfies_range((24, 20, 9), ">=24.21.0 <25.0.0"))
        self.assertFalse(npc.satisfies_range((25, 0, 0), ">=24.21.0 <25.0.0"))
        self.assertFalse(npc.satisfies_range((23, 9, 9), ">=24.21.0 <25.0.0"))
        self.assertFalse(npc.satisfies_range(None, ">=24.21.0 <25.0.0"))

    def test_caret_and_exact(self):
        self.assertTrue(npc.satisfies_range((24, 99, 0), "^24.21.0"))
        self.assertFalse(npc.satisfies_range((25, 0, 0), "^24.21.0"))
        self.assertTrue(npc.satisfies_range((7, 0, 2), "7.0.2"))
        self.assertFalse(npc.satisfies_range((7, 0, 3), "7.0.2"))

    def test_parse_version(self):
        self.assertEqual(npc.parse_version("v24.21.0"), (24, 21, 0))
        self.assertEqual(npc.parse_version("Version 7.0.2"), (7, 0, 2))
        self.assertIsNone(npc.parse_version("no version here"))


class ScanTest(unittest.TestCase):
    def test_clean_text_passes(self):
        self.assertEqual(npc.scan_text("export const x = 1;\n// dist/client.js\n"), [])

    def test_redaction_regex_source_is_not_a_leak(self):
        snippet = (
            'const SENSITIVE_KEY_PATTERN = /((?:authorization|secret|api[_-]?key)'
            'token)(?:"|\')?\\s*[:=]\\s*)(?:"[^"]*"|'
            "[^\\s,;}\\]]+)/gi; const BEARER_PATTERN = /\\b(Bearer)\\s+"
            '[A-Za-z0-9._~+/=-]+/gi; const KNOWN = /\\b(?:sk-[A-Za-z0-9_-]{8,}|'
            'gh[pousr]_[A-Za-z0-9]{10,}|eyJ[A-Za-z0-9_-]+\\.[A-Za-z0-9_-]+\\.[A-Za-z0-9_-]+)\\b/g;'
        )
        self.assertEqual(npc.scan_text(snippet), [])

    def test_secret_values_are_detected(self):
        for text in (
            "key = sk-1234567890abcdef",
            "ghp_1234567890abcdef",
            "AKIA1234567890ABCDEF",
            "Authorization: Bearer abcdefghijklmnop",
            'api_key = "supersecretvalue"',
        ):
            self.assertTrue(npc.scan_text(text), text)

    def test_absolute_paths_are_detected(self):
        self.assertIn("absolute-path", npc.scan_text("built in /home/rubentxu/work/x.ts"))
        self.assertIn("absolute-path", npc.scan_text("see /var/mnt/DiscoAgentic/x"))


class MembersTest(unittest.TestCase):
    def test_forbidden_members(self):
        bad = npc.forbidden_members(
            [
                "dist/client.js",
                "dist/client.test.mjs",
                "fixtures/sample.json",
                ".env",
                "src/client.ts",
                "../escape.js",
                "node_modules/dep/index.js",
            ]
        )
        self.assertIn("dist/client.test.mjs", bad)
        self.assertIn("fixtures/sample.json", bad)
        self.assertIn(".env", bad)
        self.assertIn("src/client.ts", bad)
        self.assertIn("../escape.js", bad)
        self.assertIn("node_modules/dep/index.js", bad)
        self.assertNotIn("dist/client.js", bad)


class ManifestTest(unittest.TestCase):
    def load_real(self):
        return json.loads((SDK / "package.json").read_text())

    def test_real_manifest_is_publish_ready(self):
        self.assertEqual(npc.validate_manifest(self.load_real(), SDK), [])

    def test_private_manifest_is_rejected(self):
        manifest = self.load_real()
        manifest["private"] = True
        errors = npc.validate_manifest(manifest, SDK)
        self.assertTrue(any("private" in e for e in errors), errors)

    def test_install_script_is_rejected(self):
        manifest = self.load_real()
        manifest["scripts"]["postinstall"] = "node evil.js"
        errors = npc.validate_manifest(manifest, SDK)
        self.assertTrue(any("postinstall" in e for e in errors), errors)

    def test_runtime_dependencies_are_rejected(self):
        manifest = self.load_real()
        manifest["dependencies"] = {"left-pad": "1.0.0"}
        errors = npc.validate_manifest(manifest, SDK)
        self.assertTrue(any("dependencies" in e for e in errors), errors)

    def test_export_targets_are_exact(self):
        targets = npc.export_targets(self.load_real())
        self.assertEqual(
            targets,
            [
                "dist/generated/boards.d.ts",
                "dist/generated/boards.js",
                "dist/index.d.ts",
                "dist/index.js",
                "dist/recipe.d.ts",
                "dist/recipe.js",
            ],
        )

    def test_expected_members_match_whitelist(self):
        expected = npc.expected_members(self.load_real(), SDK)
        self.assertEqual(
            expected,
            {
                "package.json",
                "README.md",
                "LICENSE",
                "dist/index.js",
                "dist/index.d.ts",
                "dist/client.js",
                "dist/client.d.ts",
                "dist/recipe.js",
                "dist/recipe.d.ts",
                "dist/generated/boards.js",
                "dist/generated/boards.d.ts",
            },
        )


class PreflightTest(unittest.TestCase):
    """Preflight branches, driven with a forged toolchain.

    `shutil.which`, `run_command` and `resolve_tsc` are stubbed so
    each rejection reason is exercised deterministically; the
    same reasons are also captured for real, via PATH shims, in
    the negative_preflight receipt section of a full lane run.
    """

    def load_real(self):
        return json.loads((SDK / "package.json").read_text())

    @staticmethod
    def fake_run(node_ver="v24.21.0", npm_ver="11.19.0", tsc_ver="Version 7.0.2"):
        def _run(cmd, cwd=None, env=None):
            base = Path(str(cmd[0])).name
            if base == "node":
                return (0, node_ver + "\n", "")
            if base == "npm":
                return (0, npm_ver + "\n", "")
            return (0, tsc_ver + "\n", "")

        return _run

    def run_preflight(self, which_map, run_fake, tsc_resolved="/fake/tsc", manifest=None):
        manifest = manifest if manifest is not None else self.load_real()
        with mock.patch.object(
            npc.shutil, "which", lambda name, path=None: which_map.get(name)
        ), mock.patch.object(npc, "run_command", run_fake), mock.patch.object(
            npc, "resolve_tsc", lambda sdk_dir: tsc_resolved
        ):
            return npc.preflight(REPO, SDK, manifest)

    def assert_reason(self, expected, *args, **kwargs):
        with self.assertRaises(npc.PackCheckError) as caught:
            self.run_preflight(*args, **kwargs)
        self.assertEqual(caught.exception.reason, expected)
        return caught.exception

    def test_happy_path_returns_facts(self):
        facts = self.run_preflight(
            {"node": "/fake/node", "npm": "/fake/npm"}, self.fake_run()
        )
        self.assertEqual(facts["node"], "24.21.0")
        self.assertEqual(facts["npm"], "11.19.0")
        self.assertEqual(facts["typescript"], "7.0.2")

    def test_node_missing(self):
        error = self.assert_reason("node-missing", {}, self.fake_run())
        self.assertIn("engines.node", error.detail)

    def test_node_version_incompatible(self):
        error = self.assert_reason(
            "node-version-incompatible",
            {"node": "/fake/node", "npm": "/fake/npm"},
            self.fake_run(node_ver="v25.9.0"),
        )
        self.assertIn("25.9.0", error.detail)
        self.assertIn(">=24.21.0 <25.0.0", error.detail)

    def test_node_version_unparseable(self):
        self.assert_reason(
            "node-version-incompatible",
            {"node": "/fake/node", "npm": "/fake/npm"},
            self.fake_run(node_ver="weird"),
        )

    def test_npm_missing(self):
        self.assert_reason(
            "npm-missing", {"node": "/fake/node"}, self.fake_run()
        )

    def test_tsc_missing(self):
        error = self.assert_reason(
            "tsc-missing",
            {"node": "/fake/node", "npm": "/fake/npm"},
            self.fake_run(),
            tsc_resolved=None,
        )
        self.assertIn("7.0.2", error.detail)

    def test_typescript_version_mismatch(self):
        error = self.assert_reason(
            "typescript-version-mismatch",
            {"node": "/fake/node", "npm": "/fake/npm"},
            self.fake_run(tsc_ver="Version 5.9.0"),
        )
        self.assertIn("5.9.0", error.detail)
        self.assertIn("7.0.2", error.detail)

    def test_typescript_version_unparseable(self):
        self.assert_reason(
            "typescript-version-mismatch",
            {"node": "/fake/node", "npm": "/fake/npm"},
            self.fake_run(tsc_ver="Version nope"),
        )

    def test_manifest_invalid_precedes_toolchain(self):
        manifest = self.load_real()
        manifest["private"] = True
        self.assert_reason(
            "manifest-invalid",
            {},
            self.fake_run(),
            manifest=manifest,
        )


class ParseHelpersTest(unittest.TestCase):
    def test_parse_fail_line(self):
        line = (
            "HDB284-FAIL reason=node-version-incompatible "
            "detail=node 25.9.0 does not satisfy engines.node "
            "'>=24.21.0 <25.0.0'; use a Node 24.21.x toolchain\n"
        )
        parsed = npc.parse_fail_line(line)
        self.assertEqual(parsed["reason"], "node-version-incompatible")
        self.assertIn("25.9.0", parsed["detail"])
        self.assertIsNone(npc.parse_fail_line("no failure here"))
        self.assertIsNone(npc.parse_fail_line(""))

    def test_parse_diag_output(self):
        parsed = npc.parse_diag_output(
            "CODE=CLI_NOT_FOUND\nMESSAGE=hodei-boards CLI not found: x (ENOENT)\n"
        )
        self.assertEqual(parsed["code"], "CLI_NOT_FOUND")
        self.assertIn("not found", parsed["message"])
        self.assertEqual(npc.parse_diag_output("nothing"), {})


class RelativizeTest(unittest.TestCase):
    def test_absolute_paths_become_relative(self):
        repo = Path("/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/hodei-boards/lab/worktrees/hdb-284")
        sdk = repo / npc.SDK_REL
        text = f"error in {sdk}/dist/client.ts at {repo}/README.md"
        out = npc.relativize(text, repo, sdk)
        self.assertNotIn("/var/mnt", out)
        self.assertIn("dist/client.ts", out)


if __name__ == "__main__":
    unittest.main()
