#!/usr/bin/env python3
"""Tests for deploy/code-mode/check.py (HDB-282).

Run: python3 -m unittest discover -s deploy/code-mode -p 'test_*.py'
A stub podman script (baked per scenario) answers version/info/
image probes and logs every invocation, so fail-closed cases can
prove no recipe `run` was ever issued. The real container run is
exercised by generating compat/evidence/hdb-282/receipt.json and
by the Rust code_mode integration tests.
"""

import importlib.util
import json
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("code_mode_check", HERE / "check.py")
CHECK = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECK)

MANIFEST = json.loads((HERE / "manifest.json").read_text(encoding="utf-8"))
PINNED_HEX = MANIFEST["image"]["digest"].split(":", 1)[1]
ZERO_HEX = "0" * 64


def stub_podman(directory, *, version="6.2.1", rootless="true", exists=0,
                inspect_hex=None, log_name="invocations.log"):
    if inspect_hex is None:
        inspect_hex = PINNED_HEX
    log = directory / log_name
    script = directory / "podman-stub"
    script.write_text(
        "#!/bin/sh\n"
        f'echo "$@" >> "{log}"\n'
        'case "$1" in\n'
        f'  --version) echo "podman version {version}"; exit 0 ;;\n'
        f'  info) echo "{rootless}"; exit 0 ;;\n'
        "  image)\n"
        '    if [ "$2" = "exists" ]; then '
        f"exit {exists}; fi\n"
        '    if [ "$2" = "inspect" ]; then '
        f"echo '[{{\"RepoDigests\":[\"docker.io/library/python@sha256:{inspect_hex}\"],"
        f"\"Digest\":\"sha256:{inspect_hex}\"}}]'; exit 0; fi ;;\n"
        "  run)\n"
        '    case " $* " in *" --version "*)\n'
        '      echo "Python 3.12.16"; exit 0 ;;\n'
        "    esac\n"
        "    cat >/dev/null\n"
        "    printf '{\\\"count\\\":2,\\\"ids\\\":[\\\"SYN-2\\\",\\\"SYN-3\\\"]}\\n'\n"
        '    echo "HDB91_CALLS=1" >&2\n'
        "    exit 0 ;;\n"
        "  ps) exit 0 ;;\n"
        "  kill|rm) exit 0 ;;\n"
        "esac\n"
        "exit 0\n",
        encoding="utf-8",
    )
    script.chmod(script.stat().st_mode | stat.S_IEXEC)
    return script, log


class PureParsingTests(unittest.TestCase):
    def test_podman_version_parsing(self):
        self.assertEqual(CHECK.parse_podman_version("podman version 6.2.1"), (6, 2, 1))
        self.assertEqual(CHECK.parse_podman_version("podman version 4.0"), (4, 0, 0))
        self.assertEqual(CHECK.parse_podman_version("podman version v5.1.2"), (5, 1, 2))
        self.assertIsNone(CHECK.parse_podman_version("no numbers here"))
        self.assertIsNone(CHECK.parse_podman_version(""))

    def test_pinned_digest_validation(self):
        self.assertEqual(CHECK.pinned_digest(MANIFEST["image"]["reference"]), PINNED_HEX)
        self.assertIsNone(CHECK.pinned_digest("docker.io/library/python:3.12-slim"))
        self.assertIsNone(CHECK.pinned_digest("img@sha256:abc"))
        self.assertIsNone(CHECK.pinned_digest(f"img@sha512:{PINNED_HEX}"))

    def test_inspect_digest_matches(self):
        hit = [{"RepoDigests": [f"docker.io/library/python@sha256:{PINNED_HEX}"]}]
        self.assertTrue(CHECK.inspect_digest_matches(hit, PINNED_HEX))
        miss = [{"RepoDigests": [f"docker.io/library/python@sha256:{ZERO_HEX}"],
                 "Digest": f"sha256:{ZERO_HEX}"}]
        self.assertFalse(CHECK.inspect_digest_matches(miss, PINNED_HEX))
        self.assertFalse(CHECK.inspect_digest_matches([], PINNED_HEX))


class EnvironmentTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="hdb282-check-"))
        self.addCleanup(lambda: shutil.rmtree(self.tmp, ignore_errors=True))

    def test_ready_with_verified_stub(self):
        stub, _log = stub_podman(self.tmp)
        report = CHECK.check_environment(MANIFEST, podman_override=str(stub))
        self.assertTrue(report["ready"], report)
        self.assertEqual(report["reasons"], [])
        self.assertEqual(report["podmanVersion"], "6.2.1")
        self.assertTrue(report["rootless"])
        self.assertTrue(report["imageVerified"])

    def test_missing_runtime_fails_closed(self):
        report = CHECK.check_environment(
            MANIFEST, podman_override="/nonexistent-hdb282/podman"
        )
        self.assertFalse(report["ready"])
        self.assertEqual(report["reasons"], ["podman_missing"])

    def test_too_old_podman_fails_closed(self):
        stub, _log = stub_podman(self.tmp, version="3.4.2")
        report = CHECK.check_environment(MANIFEST, podman_override=str(stub))
        self.assertFalse(report["ready"])
        self.assertIn("podman_too_old", report["reasons"])

    def test_rootful_podman_fails_closed(self):
        stub, _log = stub_podman(self.tmp, rootless="false")
        report = CHECK.check_environment(MANIFEST, podman_override=str(stub))
        self.assertFalse(report["ready"])
        self.assertIn("not_rootless", report["reasons"])

    def test_digest_mismatch_fails_closed(self):
        stub, _log = stub_podman(self.tmp, inspect_hex=ZERO_HEX)
        report = CHECK.check_environment(MANIFEST, podman_override=str(stub))
        self.assertFalse(report["ready"])
        self.assertTrue(report["imagePresent"])
        self.assertFalse(report["imageVerified"])
        self.assertIn("image_digest_mismatch", report["reasons"])

    def test_unpinned_tag_fails_closed(self):
        stub, _log = stub_podman(self.tmp)
        report = CHECK.check_environment(
            MANIFEST,
            podman_override=str(stub),
            image_override="docker.io/library/python:3.12-slim",
        )
        self.assertFalse(report["ready"])
        self.assertIn("image_unpinned", report["reasons"])


class ReceiptTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="hdb282-receipt-"))
        self.addCleanup(lambda: shutil.rmtree(self.tmp, ignore_errors=True))
        bundle = self.tmp / "bundle"
        bundle.mkdir()
        shutil.copy(HERE / "manifest.json", bundle / "manifest.json")
        shutil.copy(HERE / "recipe.py", bundle / "recipe.py")
        shutil.copy(HERE / "input.synthetic.json", bundle / "input.synthetic.json")
        self.bundle = bundle

    def run_checker(self, stub, *extra):
        return subprocess.run(
            [sys.executable, str(HERE / "check.py"),
             "--manifest", str(self.bundle / "manifest.json"),
             "--podman", str(stub), *extra],
            capture_output=True, text=True, timeout=60, check=False,
        )

    def test_receipt_passes_with_stub_podman(self):
        stub, _log = stub_podman(self.tmp)
        receipt_path = self.tmp / "receipt.json"
        completed = self.run_checker(
            stub, "--run-receipt", "--negative-probes",
            "--receipt", str(receipt_path), "--json",
        )
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
        self.assertEqual(receipt["verdict"], "PASS")
        self.assertTrue(receipt["runPerformed"])
        self.assertEqual(receipt["outputSha256"],
                         MANIFEST["synthetic"]["expectedReceipt"]["outputSha256"])
        self.assertEqual(receipt["calls"], 1)
        self.assertEqual(receipt["cleanup"]["leftoverContainers"], 0)
        self.assertEqual(len(receipt["negativeProbes"]), 2)
        for probe in receipt["negativeProbes"]:
            self.assertFalse(probe["ready"], probe)

    def test_receipt_never_runs_when_unverified(self):
        stub, log = stub_podman(self.tmp, inspect_hex=ZERO_HEX)
        receipt_path = self.tmp / "receipt.json"
        completed = self.run_checker(
            stub, "--run-receipt", "--receipt", str(receipt_path)
        )
        self.assertEqual(completed.returncode, 1)
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
        self.assertEqual(receipt["verdict"], "FAIL")
        self.assertFalse(receipt["runPerformed"])
        invocations = log.read_text(encoding="utf-8") if log.exists() else ""
        run_lines = [line for line in invocations.splitlines()
                     if line.startswith("run ")]
        self.assertEqual(run_lines, [], invocations)


if __name__ == "__main__":
    unittest.main()
