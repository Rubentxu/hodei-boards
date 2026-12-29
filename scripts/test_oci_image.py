#!/usr/bin/env python3
"""Unit tests for the OCI entrypoint and Dockerfile contract (HDB-285).

The entrypoint tests run the real deploy/oci/entrypoint.sh on the
host against a stub `hodei-boards` binary that records its argv, so
the explicit-bootstrap semantics are proven without a container:
empty data initializes only with HODEI_BOARDS_BOOTSTRAP=1, partial
state always refuses without writing, a failed init aborts loudly
and the server never starts over it. The Dockerfile checks pin the
single-definition contract: digest-pinned base, version-pinned
packages, no silent init anywhere.
"""

import os
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
ENTRYPOINT = REPO / "deploy/oci/entrypoint.sh"
DOCKERFILE = REPO / "deploy/oci/Dockerfile"

STUB = """#!/bin/sh
echo "$@" >> "$STUB_LOG"
case "${1:-}" in
  init)
    if [ "${STUB_INIT_FAIL:-0}" = "1" ]; then
      echo "stub init failure" >&2
      exit 3
    fi
    mkdir -p backlog
    printf 'project_name: stub\\n' > backlog/config.yml
    ;;
esac
exit "${STUB_EXIT:-0}"
"""


class EntrypointTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.data = self.root / "data"
        self.data.mkdir()
        self.bindir = self.root / "bin"
        self.bindir.mkdir()
        stub = self.bindir / "hodei-boards"
        stub.write_text(STUB)
        stub.chmod(0o755)
        self.log = self.root / "stub.log"
        self.log.write_text("")

    def tearDown(self):
        self.tmp.cleanup()

    def run_entrypoint(self, *args, bootstrap=None, extra_env=None):
        env = dict(os.environ)
        env["PATH"] = f"{self.bindir}:{env['PATH']}"
        env["HODEI_BOARDS_DATA_DIR"] = str(self.data)
        env["STUB_LOG"] = str(self.log)
        env.pop("HODEI_BOARDS_BOOTSTRAP", None)
        if bootstrap is not None:
            env["HODEI_BOARDS_BOOTSTRAP"] = bootstrap
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            ["/bin/sh", str(ENTRYPOINT), *args],
            capture_output=True, text=True, env=env, timeout=60,
        )

    def calls(self):
        return [line for line in self.log.read_text().splitlines() if line.strip()]

    def test_existing_project_served_as_is(self):
        (self.data / "backlog").mkdir()
        (self.data / "backlog/config.yml").write_text("project_name: x\n")
        proc = self.run_entrypoint("browser", "--host", "0.0.0.0", "--port", "6420")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.calls(), ["browser --host 0.0.0.0 --port 6420"])

    def test_empty_without_bootstrap_refuses_and_writes_nothing(self):
        proc = self.run_entrypoint("browser", "--port", "6420")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("HODEI_BOARDS_BOOTSTRAP=1", proc.stderr)
        self.assertEqual(self.calls(), [])
        self.assertEqual(list(self.data.iterdir()), [])

    def test_empty_with_bootstrap_initializes_then_serves(self):
        proc = self.run_entrypoint(
            "browser", "--host", "0.0.0.0", "--port", "6420", bootstrap="1")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(
            self.calls(),
            [
                'init Hodei Boards --defaults --no-git '
                '--agent-instructions none',
                "browser --host 0.0.0.0 --port 6420",
            ],
        )
        self.assertTrue((self.data / "backlog/config.yml").is_file())

    def test_bootstrap_value_other_than_1_refuses(self):
        proc = self.run_entrypoint("browser", bootstrap="true")
        self.assertEqual(proc.returncode, 1)
        self.assertEqual(self.calls(), [])

    def test_partial_backlog_state_refuses_without_writing(self):
        backlog = self.data / "backlog"
        backlog.mkdir()
        sentinel = backlog / "sentinel.txt"
        sentinel.write_text("keep me\n")
        proc = self.run_entrypoint("browser", bootstrap="1")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("requires recovery", proc.stderr)
        self.assertEqual(self.calls(), [])
        self.assertEqual(sentinel.read_text(), "keep me\n")
        self.assertFalse((backlog / "config.yml").exists())

    def test_partial_operational_state_refuses_without_writing(self):
        state = self.data / ".hodei-boards"
        state.mkdir()
        (state / "keep.txt").write_text("keep\n")
        proc = self.run_entrypoint("browser", bootstrap="1")
        self.assertEqual(proc.returncode, 1)
        self.assertEqual(self.calls(), [])
        self.assertEqual((state / "keep.txt").read_text(), "keep\n")

    def test_failed_init_aborts_loudly_without_serving(self):
        proc = self.run_entrypoint(
            "browser", bootstrap="1", extra_env={"STUB_INIT_FAIL": "1"})
        self.assertEqual(proc.returncode, 3)
        self.assertIn("stub init failure", proc.stderr)
        self.assertEqual(
            self.calls(),
            ['init Hodei Boards --defaults --no-git --agent-instructions none'],
        )

    def test_leading_dash_args_pass_straight_through(self):
        proc = self.run_entrypoint("--version")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.calls(), ["--version"])
        self.assertEqual(list(self.data.iterdir()), [])


class DockerfileContractTest(unittest.TestCase):
    def setUp(self):
        self.dockerfile = DOCKERFILE.read_text()
        self.entrypoint_text = ENTRYPOINT.read_text()

    def test_single_dockerfile_only(self):
        oci = REPO / "deploy/oci"
        dockerfiles = sorted(
            p.name for p in oci.iterdir()
            if p.name == "Dockerfile" or p.name.startswith("Dockerfile.")
        )
        self.assertEqual(dockerfiles, ["Dockerfile"])

    def test_base_pinned_by_digest(self):
        self.assertIn(
            "docker.io/library/debian:trixie-slim@sha256:", self.dockerfile)

    def test_packages_pinned_by_version(self):
        self.assertIn("busybox-static=1:1.37.0-6+b9", self.dockerfile)
        self.assertIn("ca-certificates=20250419+deb13u1", self.dockerfile)

    def test_no_silent_init(self):
        for text in (self.dockerfile, self.entrypoint_text):
            self.assertNotIn("|| true", text)
            self.assertNotIn(">/dev/null 2>&1", text)
            self.assertNotIn("2>/dev/null ||", text)

    def test_main_process_is_the_binary_via_exec(self):
        self.assertTrue(self.entrypoint_text.rstrip().endswith('exec hodei-boards "$@"'))
        self.assertIn('ENTRYPOINT ["/usr/local/bin/hodei-boards-entrypoint"]',
                      self.dockerfile)
        self.assertIn("STOPSIGNAL SIGTERM", self.dockerfile)

    def test_user_is_uid_10001(self):
        self.assertIn("--uid 10001", self.dockerfile)
        self.assertIn("--gid 10001", self.dockerfile)
        self.assertIn("USER boards", self.dockerfile)

    def test_entrypoint_is_executable(self):
        mode = ENTRYPOINT.stat().st_mode
        self.assertTrue(mode & stat.S_IXUSR, oct(mode))


if __name__ == "__main__":
    unittest.main(verbosity=2)
