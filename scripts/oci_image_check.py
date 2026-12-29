#!/usr/bin/env python3
"""Build the unified OCI image and probe it (HDB-285).

Single image definition: ``deploy/oci/Dockerfile`` builds the same
artifact with Podman and with Docker from exactly one input set: the
build-once release binary (HDB-279, never rebuilt here), the
checked-in entrypoint, and the product legal texts. The base image
is pinned by digest and must already exist in the local store: the
podman path builds with ``--pull=never`` and both runners check
presence before building, so a missing base is BLOCKED (exit 2)
instead of a silent download.

Probes (each PASS/FAIL, recorded in the receipt):

- image metadata: UID 10001 user, OCI labels bound to the binary's
  own --version identity, entrypoint/CMD, stop signal, port;
- empty data without bootstrap: refuses to start and writes nothing;
- empty data with HODEI_BOARDS_BOOTSTRAP=1: initializes and serves
  /healthz and /readyz under a read-only root filesystem;
- restart over the initialized volume without bootstrap: served;
- partial state (backlog/ without config) with bootstrap: refuses
  and writes nothing;
- SIGTERM to the main process: clean exit code 0;
- absence of git, python, podman, docker, cargo and rustc inside
  the image; UID/GID 10001; root filesystem refuses writes.

Usage:
  python3 scripts/oci_image_check.py --binary <build-once binary>
      [--runner podman|docker] [--tag hodei-boards:0.1.0]
      [--receipt PATH] [--keep-image]

Exit codes: 0 all probes PASS, 1 any probe FAIL, 2 BLOCKED
preflight (runner, binary or pinned base image missing locally).
"""

import argparse
import hashlib
import json
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
BASE_IMAGE = (
    "docker.io/library/debian:trixie-slim"
    "@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0"
)
DATA_DIR = "/var/lib/hodei-boards"
VERSION_LINE = re.compile(
    r"^hodei-boards (?P<version>\S+) "
    r"\(revision (?P<revision>[0-9a-f]{12})(?P<dirty>-dirty)?, "
    r"profile (?P<profile>\S+)\)$"
)
STAGED_FILES = (
    ("entrypoint.sh", REPO / "deploy/oci/entrypoint.sh"),
    ("LICENSE", REPO / "LICENSE"),
    ("NOTICE-web.md", REPO / "crates/hodei-boards/assets/web/NOTICE.md"),
    ("Geist-OFL.txt", REPO / "crates/hodei-boards/assets/web/Geist-OFL.txt"),
)


def run_cmd(cmd, timeout=180, input_data=None):
    """Run a command, returning (exit_code, stdout, stderr) as text."""
    proc = subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        timeout=timeout,
        input=input_data,
        check=False,
    )
    return proc.returncode, proc.stdout, proc.stderr


def tail(text, limit=400):
    flat = " ".join((text or "").split())
    return flat[-limit:] if len(flat) > limit else flat


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def probe(probes, probe_id, ac, ok, detail):
    probes.append(
        {
            "id": probe_id,
            "ac": ac,
            "status": "PASS" if ok else "FAIL",
            "detail": detail,
        }
    )


class ImageCheck:
    def __init__(self, runner, tag, binary, keep_image):
        self.runner = runner
        self.tag = tag
        self.binary = Path(binary)
        self.keep_image = keep_image
        self.probes = []
        self.containers = []
        self.volumes = []
        self.suffix = secrets.token_hex(4)
        self.image_id = None
        self.config = {}

    def run(self, *args, **kwargs):
        return run_cmd([self.runner, *args], **kwargs)

    def container_run(self, *args, **kwargs):
        return run_cmd([self.runner, "run", *args], **kwargs)

    # -- lifecycle helpers -------------------------------------------------
    def volume(self, stem):
        name = f"hdb285-{stem}-{self.suffix}"
        code, out, err = self.run("volume", "create", name, timeout=60)
        if code != 0:
            raise RuntimeError(f"volume create failed rc={code}: {tail(out + err)}")
        self.volumes.append(name)
        return name

    def volume_files(self, volume):
        code, out, err = self.container_run(
            "--rm", "--entrypoint", "/bin/sh",
            "-v", f"{volume}:{DATA_DIR}", self.tag,
            "-c", f"find {DATA_DIR} -mindepth 1 | sort",
            timeout=120,
        )
        if code != 0:
            raise RuntimeError(f"volume listing failed rc={code}: {tail(out + err)}")
        return [line for line in out.splitlines() if line.strip()]

    def host_http(self, port, path):
        request = urllib.request.Request(
            f"http://127.0.0.1:{port}{path}", headers={"Host": "127.0.0.1"}
        )
        try:
            with urllib.request.urlopen(request, timeout=10) as response:
                return response.status, response.read().decode("utf-8", "replace")
        except urllib.error.HTTPError as error:
            return error.code, error.read().decode("utf-8", "replace")

    def wait_ready(self, port, seconds=60):
        deadline = time.time() + seconds
        last = "no attempt"
        while time.time() < deadline:
            try:
                status, body = self.host_http(port, "/readyz")
                if status == 200:
                    return status, body
                last = f"readyz status={status} body={tail(body, 120)}"
            except Exception as error:  # noqa: BLE001 - server not up yet
                last = f"{type(error).__name__}: {error}"
            time.sleep(1)
        raise RuntimeError(f"/readyz did not become 200 within {seconds}s ({last})")

    def inspect_container(self, name):
        code, out, err = self.run("inspect", name, timeout=60)
        if code != 0:
            raise RuntimeError(f"inspect {name} failed rc={code}: {tail(out + err)}")
        data = json.loads(out)
        return data[0] if isinstance(data, list) else data

    def wait_exited(self, name, seconds=45):
        deadline = time.time() + seconds
        while time.time() < deadline:
            state = self.inspect_container(name).get("State", {})
            if state.get("Status") == "exited" or state.get("ExitCode") is not None and not state.get("Running", True):
                return state
            time.sleep(1)
        raise RuntimeError(f"container {name} did not exit within {seconds}s")

    # -- probes ------------------------------------------------------------
    def check_metadata(self, identity):
        code, out, err = self.run("image", "inspect", self.tag, timeout=60)
        if code != 0:
            probe(self.probes, "image_metadata", "AC1", False,
                  f"image inspect failed rc={code}: {tail(out + err)}")
            return
        data = json.loads(out)
        image = data[0] if isinstance(data, list) else data
        self.image_id = image.get("Id")
        self.config = image.get("Config", {}) or {}
        user = self.config.get("User", "")
        entrypoint = self.config.get("Entrypoint") or []
        cmd = self.config.get("Cmd") or []
        labels = self.config.get("Labels") or {}
        env = self.config.get("Env") or []
        ports = self.config.get("ExposedPorts") or {}
        title = labels.get("org.opencontainers.image.title") == "hodei-boards"
        version = labels.get("org.opencontainers.image.version") == identity["version"]
        revision = labels.get("org.opencontainers.image.revision") == identity["revision"]
        licenses = labels.get("org.opencontainers.image.licenses") == "MIT"
        stopsignal = str(self.config.get("StopSignal", ""))
        checks = {
            "user boards/10001": user in ("boards", "10001", "10001:10001"),
            "entrypoint": entrypoint == ["/usr/local/bin/hodei-boards-entrypoint"],
            "cmd browser 6420": "browser" in cmd and "6420" in cmd,
            "label title": title,
            "label version=binario": version,
            "label revision=binario": revision,
            "label licenses MIT": licenses,
            "env HOME": any(e.startswith("HOME=") for e in env),
            "env cache dir": any(e.startswith("HODEI_BOARDS_CACHE_DIR=") for e in env),
            "port 6420/tcp": "6420/tcp" in ports,
            "stopsignal SIGTERM": stopsignal in ("SIGTERM", "15", "signal.Terminate"),
        }
        failed = [name for name, ok in checks.items() if not ok]
        probe(self.probes, "image_metadata", "AC1", not failed,
              f"user={user!r} entrypoint={entrypoint!r} cmd={cmd!r} "
              f"labels(title={title} version={version} revision={revision} "
              f"licenses={licenses}) stopsig={stopsignal!r} "
              f"failed={failed}")
        # Podman inspect does not surface Config.Healthcheck, and the
        # Docker-compat inspect drops it too; the HEALTHCHECK
        # instruction is still recorded in the image history, which
        # both runners expose through `history --no-trunc`.
        history = image.get("History") or []
        has_healthcheck = bool(self.config.get("Healthcheck")) or any(
            "HEALTHCHECK" in str(entry.get("created_by", "")) for entry in history
        )
        if not has_healthcheck:
            code, out, _err = self.run(
                "history", "--no-trunc", self.tag, timeout=120)
            has_healthcheck = code == 0 and "HEALTHCHECK" in out
        probe(self.probes, "image_healthcheck_present", "AC1",
              has_healthcheck,
              f"healthcheck={'present' if has_healthcheck else 'absent'}")

    def check_identity_and_user(self, binary_line):
        code, out, err = self.container_run(
            "--rm", "--entrypoint", "/usr/local/bin/hodei-boards",
            self.tag, "--version", timeout=120)
        in_image = out.strip().splitlines()[0] if out.strip() else ""
        probe(self.probes, "binary_identity_in_image", "AC1",
              code == 0 and in_image == binary_line,
              f"rc={code} in-image={in_image!r} host={binary_line!r}")
        code, out, err = self.container_run(
            "--rm", "--entrypoint", "/bin/sh", self.tag,
            "-c", "id -u; id -g; id -un", timeout=120)
        lines = [line.strip() for line in out.splitlines() if line.strip()]
        probe(self.probes, "runs_as_uid_10001", "AC1",
              code == 0 and lines[:3] == ["10001", "10001", "boards"],
              f"rc={code} id={lines[:3]!r} err={tail(err, 120)!r}")

    def check_absent_tools(self):
        code, out, err = self.container_run(
            "--rm", "--entrypoint", "/bin/sh", self.tag,
            "-c",
            "for c in git python3 python podman docker cargo rustc; do "
            "if command -v \"$c\" >/dev/null 2>&1; then echo \"PRESENT $c\"; "
            "else echo \"ABSENT $c\"; fi; done",
            timeout=120)
        present = [line.split()[-1] for line in out.splitlines()
                   if line.startswith("PRESENT ")]
        probe(self.probes, "no_git_python_podman_in_image", "AC2",
              code == 0 and not present,
              f"rc={code} present={present} out={tail(out, 200)!r}")

    def check_readonly_root(self):
        code, out, err = self.container_run(
            "--rm", "--read-only", "--tmpfs", "/tmp",
            "--entrypoint", "/bin/sh", self.tag,
            "-c", "touch /usr/local/bin/probe-write 2>/dev/null && echo WROTE || echo REFUSED",
            timeout=120)
        probe(self.probes, "read_only_root_refuses_write", "AC1",
              code == 0 and "REFUSED" in out and "WROTE" not in out,
              f"rc={code} out={tail(out, 120)!r} err={tail(err, 120)!r}")

    def check_empty_without_bootstrap(self):
        volume = self.volume("empty")
        code, out, err = self.container_run(
            "--rm", "--read-only", "--tmpfs", "/tmp",
            "-v", f"{volume}:{DATA_DIR}", self.tag, timeout=120)
        combined = out + err
        files = self.volume_files(volume)
        probe(self.probes, "empty_without_bootstrap_refused_no_write", "AC2",
              code == 1 and "HODEI_BOARDS_BOOTSTRAP=1" in combined and not files,
              f"rc={code} files={files} err={tail(combined, 200)!r}")

    def check_partial_state(self):
        volume = self.volume("partial")
        code, out, err = self.container_run(
            "--rm", "--entrypoint", "/bin/sh",
            "-v", f"{volume}:{DATA_DIR}", self.tag,
            "-c",
            f"mkdir -p {DATA_DIR}/backlog && "
            f"printf 'sentinel\\n' > {DATA_DIR}/backlog/sentinel.txt",
            timeout=120)
        if code != 0:
            probe(self.probes, "partial_state_refused_no_write", "AC2", False,
                  f"seed failed rc={code}: {tail(out + err)}")
            return
        before = self.volume_files(volume)
        code, out, err = self.container_run(
            "--rm", "--read-only", "--tmpfs", "/tmp",
            "-e", "HODEI_BOARDS_BOOTSTRAP=1",
            "-v", f"{volume}:{DATA_DIR}", self.tag, timeout=120)
        combined = out + err
        after = self.volume_files(volume)
        probe(self.probes, "partial_state_refused_no_write", "AC2",
              code == 1 and "requires recovery" in combined
              and before == after
              and not any(f.endswith("backlog/config.yml") for f in after),
              f"rc={code} before={before} after={after} err={tail(combined, 200)!r}")

    def start_server(self, name, volume, bootstrap):
        port = free_port()
        args = [
            "-d", "--name", name, "--read-only", "--tmpfs", "/tmp",
            "-v", f"{volume}:{DATA_DIR}",
            "-p", f"127.0.0.1:{port}:6420",
        ]
        if bootstrap:
            args += ["-e", "HODEI_BOARDS_BOOTSTRAP=1"]
        args.append(self.tag)
        code, out, err = self.container_run(*args, timeout=120)
        if code != 0:
            raise RuntimeError(f"server start failed rc={code}: {tail(out + err)}")
        self.containers.append(name)
        return port

    def check_bootstrap_sigterm_restart(self):
        volume = self.volume("main")
        name = f"hdb285-server-{self.suffix}"
        port = self.start_server(name, volume, bootstrap=True)
        try:
            _status, ready_body = self.wait_ready(port)
            health_status, health_body = self.host_http(port, "/healthz")
            files = self.volume_files(volume)
            probe(self.probes, "empty_with_bootstrap_serves", "AC1",
                  health_status == 200
                  and '"ready":true' in ready_body.replace(" ", "")
                  and any(f.endswith("backlog/config.yml") for f in files),
                  f"healthz={health_status} body={tail(health_body, 80)!r} "
                  f"ready={tail(ready_body, 120)!r} initialized={any(f.endswith('backlog/config.yml') for f in files)}")
        except Exception as error:  # noqa: BLE001 - recorded as probe failure
            probe(self.probes, "empty_with_bootstrap_serves", "AC1", False,
                  f"{type(error).__name__}: {error}")
            return
        # SIGTERM straight to PID 1 (the binary, via exec); stop is
        # the fallback on runners that reject `kill -s`.
        started = time.time()
        code, out, err = self.run("kill", "-s", "SIGTERM", name, timeout=60)
        method = "kill -s SIGTERM"
        if code != 0:
            code, out, err = self.run("stop", "--time", "15", name, timeout=120)
            method = "stop (SIGTERM + grace)"
        try:
            state = self.wait_exited(name)
            elapsed = round(time.time() - started, 1)
            probe(self.probes, "sigterm_clean_exit", "AC2",
                  state.get("ExitCode") == 0,
                  f"method={method} kill_rc={code} "
                  f"exit_code={state.get('ExitCode')} elapsed_s={elapsed}")
        except Exception as error:  # noqa: BLE001
            probe(self.probes, "sigterm_clean_exit", "AC2", False,
                  f"method={method} {type(error).__name__}: {error}")
            return
        # Restart on the initialized volume without bootstrap.
        self.run("rm", "-f", name, timeout=60)
        self.containers.remove(name)
        name2 = f"hdb285-restart-{self.suffix}"
        try:
            port2 = self.start_server(name2, volume, bootstrap=False)
            self.wait_ready(port2)
            probe(self.probes, "restart_without_bootstrap_serves", "AC1", True,
                  "readyz 200 on the initialized volume without HODEI_BOARDS_BOOTSTRAP")
        except Exception as error:  # noqa: BLE001
            probe(self.probes, "restart_without_bootstrap_serves", "AC1", False,
                  f"{type(error).__name__}: {error}")
        finally:
            self.run("stop", "--time", "15", name2, timeout=120)

    def cleanup(self):
        for name in self.containers:
            self.run("rm", "-f", name, timeout=120)
        self.containers.clear()
        for volume in self.volumes:
            self.run("volume", "rm", "-f", volume, timeout=120)
        self.volumes.clear()
        if not self.keep_image:
            self.run("rmi", "-f", self.tag, timeout=300)


def parse_identity(binary):
    code, out, err = run_cmd([str(binary), "--version"], timeout=60)
    line = out.strip().splitlines()[0] if out.strip() else ""
    match = VERSION_LINE.match(line)
    if code != 0 or match is None:
        raise ValueError(
            f"binary --version not recognizable (rc={code}): {tail(out + err, 200)}"
        )
    return line, match.groupdict()


def base_present(runner):
    if runner == "podman":
        code, _out, _err = run_cmd(
            ["podman", "image", "exists", BASE_IMAGE], timeout=60)
    else:
        code, _out, _err = run_cmd(
            ["docker", "image", "inspect", BASE_IMAGE,
             "--format", "{{.Id}}"], timeout=60)
    return code == 0


def stage_context(binary):
    stage = Path(tempfile.mkdtemp(prefix="hdb285-stage-"))
    shutil.copy2(binary, stage / "hodei-boards")
    for name, source in STAGED_FILES:
        if not source.is_file():
            raise ValueError(f"staged source missing: {source}")
        shutil.copy2(source, stage / name)
    return stage


def build_image(check, identity):
    stage = stage_context(check.binary)
    try:
        args = [
            "build", "-f", str(REPO / "deploy/oci/Dockerfile"),
            "--build-arg", f"HODEI_BOARDS_VERSION={identity['version']}",
            "--build-arg", f"SOURCE_REVISION={identity['revision']}",
            "-t", check.tag,
        ]
        if check.runner == "podman":
            args.append("--pull=never")
        args.append(str(stage))
        code, out, err = run_cmd([check.runner, *args], timeout=1200)
        return code, out, err
    finally:
        shutil.rmtree(stage, ignore_errors=True)


def verdicts(probes):
    result = {}
    for ac in ("AC1", "AC2"):
        selected = [p for p in probes if p["ac"] == ac]
        result[ac] = (
            "PASS" if selected and all(p["status"] == "PASS" for p in selected)
            else "FAIL"
        )
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", required=True, help="build-once release binary")
    parser.add_argument("--runner", choices=("podman", "docker"), default="podman")
    parser.add_argument("--tag", default="hodei-boards:0.1.0")
    parser.add_argument("--receipt", default=None, help="optional receipt JSON path")
    parser.add_argument("--keep-image", action="store_true")
    args = parser.parse_args(argv)

    receipt = {
        "task": "HDB-285",
        "generatedAt": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "runner": args.runner,
        "baseImage": BASE_IMAGE,
    }

    def emit(probes, code, extra=None):
        receipt["probes"] = probes
        receipt["verdicts"] = verdicts(probes)
        receipt["exitCode"] = code
        if extra:
            receipt.update(extra)
        if args.receipt:
            path = Path(args.receipt)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n")
            print(f"HDB285 receipt written to {path}")
        for item in probes:
            print(f"{item['status']:4} {item['ac']:4} {item['id']}: {item['detail']}")
        print(f"HDB285 verdicts={receipt['verdicts']} exit={code}")
        return code

    runner_path = shutil.which(args.runner)
    binary = Path(args.binary)
    if runner_path is None or not binary.is_file():
        reason = (
            f"runner {args.runner!r} not in PATH" if runner_path is None
            else f"binary not found: {binary}"
        )
        return emit(
            [{"id": "preflight", "ac": "AC1", "status": "FAIL", "detail": reason}],
            2,
        )
    try:
        binary_line, identity = parse_identity(binary)
    except (ValueError, subprocess.TimeoutExpired) as error:
        return emit(
            [{"id": "preflight", "ac": "AC1", "status": "FAIL", "detail": str(error)}],
            2,
        )
    receipt["binary"] = {
        "path": str(binary),
        "sha256": sha256_file(binary),
        "versionLine": binary_line,
    }
    _code, version_out, _err = run_cmd([args.runner, "--version"], timeout=60)
    receipt["runnerVersion"] = version_out.strip().splitlines()[0] if version_out.strip() else ""
    if args.runner == "docker":
        code, out, _err = run_cmd(
            ["docker", "version", "--format", "{{.Server.Version}}"], timeout=60)
        receipt["dockerServerVersion"] = out.strip() if code == 0 else ""
    if not base_present(args.runner):
        return emit(
            [{"id": "preflight_base_image_present", "ac": "AC1", "status": "FAIL",
              "detail": f"pinned base image not in the local store, refusing to download: {BASE_IMAGE}"}],
            2,
        )

    check = ImageCheck(args.runner, args.tag, binary, args.keep_image)
    receipt["imageTag"] = args.tag
    try:
        code, out, err = build_image(check, identity)
        if code != 0:
            probe(check.probes, "image_build", "AC1", False,
                  f"rc={code}: {tail(out + err, 600)}")
            return emit(check.probes, 1)
        probe(check.probes, "image_build", "AC1", True,
              f"built {args.tag} with {args.runner} from the staged build-once binary")
        receipt["image"] = {"id": check.image_id}
        steps = (
            lambda: check.check_metadata(identity),
            lambda: check.check_identity_and_user(binary_line),
            lambda: check.check_absent_tools(),
            lambda: check.check_readonly_root(),
            lambda: check.check_empty_without_bootstrap(),
            lambda: check.check_partial_state(),
            lambda: check.check_bootstrap_sigterm_restart(),
        )
        for step in steps:
            try:
                step()
            except Exception as error:  # noqa: BLE001 - recorded, run continues
                probe(check.probes, "probe_error", "AC1", False,
                      f"{type(error).__name__}: {error}")
        receipt["image"] = {
            "id": check.image_id,
            "user": check.config.get("User", ""),
            "entrypoint": check.config.get("Entrypoint"),
            "labels": check.config.get("Labels"),
        }
        failed = any(p["status"] == "FAIL" for p in check.probes)
        return emit(check.probes, 1 if failed else 0)
    finally:
        check.cleanup()


if __name__ == "__main__":
    sys.exit(main())


