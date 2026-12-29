#!/usr/bin/env python3
"""Gate tests for the web bundle rebuild control (HDB-277, AC2).

Run with: python3 scripts/test_rebuild_web_bundle.py

The two negative cases pin the acceptance criterion "if a source changes
or a license text is missing, the control rejects the bundle" against
regressions: each runs the real rebuild script offline (pinned oracle
checkout plus the versioned patch series, no network) against a
temporary copy tampered in exactly one way and demands exit 1. The
positive case demands exit 0 with every hash matched and the license
gate green on the committed assets. A fast patch-level test pins the
About section render count (exactly one <LegalSection /> per Settings
component) without a rebuild.
"""

import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts" / "rebuild_web_bundle.py"
ASSETS_DIR = REPO_ROOT / "crates" / "hodei-boards" / "assets" / "web"
PATCHES_DIR = ASSETS_DIR / "patches"


def run_rebuild(extra_args):
    return subprocess.run(
        [sys.executable, str(SCRIPT), *extra_args, "--out-manifest", "-"],
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
        timeout=900,
    )


class PositiveControlTest(unittest.TestCase):
    def test_committed_bundle_rebuilds_and_passes_license_gate(self):
        proc = run_rebuild([])
        self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
        manifest = json.loads(proc.stdout)
        self.assertTrue(manifest["all_match"], manifest["licenses"]["errors"])
        self.assertTrue(manifest["licenses"]["ok"], manifest["licenses"]["errors"])


class NegativeControlTest(unittest.TestCase):
    def test_altered_source_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            patches = Path(tmp) / "patches"
            shutil.copytree(PATCHES_DIR, patches)
            patch = next(patches.glob("0014*.patch"))
            text = patch.read_text(encoding="utf-8")
            self.assertIn("Permission is hereby granted", text)
            patch.write_text(
                text.replace(
                    "Permission is hereby granted",
                    "Permission is hereby grantedX",
                    1,
                ),
                encoding="utf-8",
            )
            proc = run_rebuild(["--patches-dir", str(patches)])
        self.assertEqual(proc.returncode, 1, proc.stdout[-500:] + proc.stderr[-500:])
        self.assertIn("do not match embedded assets", proc.stderr)

    def test_removed_license_notice_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            assets = Path(tmp) / "assets"
            shutil.copytree(ASSETS_DIR, assets, ignore=shutil.ignore_patterns("patches"))
            notice = assets / "NOTICE.md"
            text = notice.read_text(encoding="utf-8")
            marker = "## Avisos transitivos"
            self.assertIn(marker, text)
            notice.write_text(text[: text.index(marker)], encoding="utf-8")
            proc = run_rebuild(["--assets-dir", str(assets)])
        self.assertEqual(proc.returncode, 1, proc.stdout[-500:] + proc.stderr[-500:])
        self.assertIn("license gate", proc.stderr)


class Patch0014UniquenessTest(unittest.TestCase):
    def test_legal_section_rendered_once_per_settings_component(self):
        patch = next(PATCHES_DIR.glob("0014*.patch"))
        lines = patch.read_text(encoding="utf-8").splitlines()
        renders = [
            index
            for index, line in enumerate(lines)
            if line.startswith("+") and "<LegalSection />" in line
        ]
        # One render in Settings and one in PublishedSettings, never two
        # consecutive renders of the same section in the same parent.
        self.assertEqual(len(renders), 2, [lines[i] for i in renders])
        self.assertGreater(renders[1] - renders[0], 1)


if __name__ == "__main__":
    unittest.main()
