#!/usr/bin/env python3
"""Per-platform install+MCP+SDK+removal exercise (HDB-303).

Reproducible procedure for proving one *announced* platform
(AC1): build through the build-once lane (HDB-279), package with
``packaging/make_package.py``, install with
``packaging/install.sh`` into a clean prefix, probe MCP over stdio
with a minimal synthetic client (same handshake as the HDB-290
two-client exercise), probe the SDK-facing discovery document
(``capabilities discover --json``), install a second version and
roll back with ``packaging/rollback.sh``, then remove everything
with ``packaging/uninstall.sh`` while a sentinel user project
outside the prefix survives byte-identical.

Native-only honesty gate: the exercise only runs when the
requested ``--triple`` is the host's own triple. On any other host
it writes a NOT_RUN receipt and exits 3 without building — a cross
build or a QEMU run is never dressed up as a native test (AC2).
The same script is the procedure to run on a native arm64, macOS
or Windows runner once one exists; ``packaging/platforms.json``
records where each platform stands today.

Cargo runs serially with ``CARGO_BUILD_JOBS=2`` in a dedicated
target directory; the exercise refuses to start below 20 GiB of
available memory. Nothing touches the network or any secret.

Usage:
    python3 packaging/run_platform_exercise.py [--triple TRIPLE]
        [--work DIR] [--out RECEIPT.json]
Exit: 0 all checks PASS, 1 any FAIL, 3 NOT_RUN (triple/memory gate).
"""

import hashlib
import json
import os
import platform
import queue
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
MIN_AVAILABLE_KIB = 20 * 1024 * 1024
VERSION_LINE = re.compile(
    r"^hodei-boards (?P<version>\S+) "
    r"\(revision (?P<revision>[0-9a-f]{12})(?P<dirty>-dirty)?, "
    r"profile (?P<profile>\S+)\)$"
)


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def detect_host_triple():
    system = platform.system().lower()
    machine = platform.machine().lower()
    if system == "linux":
        arch = {"x86_64": "x86_64", "amd64": "x86_64",
                "aarch64": "aarch64", "arm64": "aarch64"}.get(machine, machine)
        return f"{arch}-unknown-linux-gnu"
    if system == "darwin":
        arch = {"x86_64": "x86_64", "arm64": "aarch64"}.get(machine, machine)
        return f"{arch}-apple-darwin"
    if system == "windows":
        arch = {"amd64": "x86_64", "x86_64": "x86_64"}.get(machine, machine)
        return f"{arch}-pc-windows-msvc"
    return f"{machine}-unknown-{system}"


def mem_available_kib():
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemAvailable:"):
                return int(line.split(":", 1)[1].split()[0])
    except (OSError, ValueError, IndexError):
        pass
    return None


def run(cmd, cwd=None, env_extra=None, timeout=1800):
    env = dict(os.environ)
    env.pop("HDB283_SIMULATE_TARGET", None)
    env.pop("HDB283_SIMULATE_GLIBC", None)
    if env_extra:
        env.update(env_extra)
    return subprocess.run(
        [str(c) for c in cmd], cwd=str(cwd) if cwd else None, env=env,
        capture_output=True, text=True, timeout=timeout, check=False,
    )


def snapshot(root):
    root = Path(root)
    if not root.exists():
        return None
    result = {}
    for path in sorted(root.rglob("*")):
        rel = path.relative_to(root).as_posix()
        if path.is_symlink():
            result[f"link:{rel}"] = os.readlink(path)
        elif path.is_file():
            result[rel] = sha256_file(path)
    return result


class SyntheticMcpClient:
    """Minimal MCP stdio client (declared synthetic, as in HDB-290)."""

    def __init__(self, binary, project_root):
        self.raw_stdout = []
        self._queue = queue.Queue()
        self._next_id = 1
        env = {"PATH": os.environ.get("PATH", "")}
        self.proc = subprocess.Popen(
            [str(binary), "mcp", "start", "--cwd", str(project_root)],
            cwd=str(project_root), env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True,
        )
        threading.Thread(target=self._collect, daemon=True).start()

    def _collect(self):
        try:
            for line in self.proc.stdout:
                line = line.rstrip("\n")
                self.raw_stdout.append(line)
                self._queue.put(line)
        except (ValueError, OSError):
            pass

    def _send(self, payload):
        self.proc.stdin.write(json.dumps(payload) + "\n")
        self.proc.stdin.flush()

    def request(self, method, params, timeout=30):
        request_id = self._next_id
        self._next_id += 1
        self._send({"jsonrpc": "2.0", "id": request_id,
                    "method": method, "params": params})
        deadline = time.time() + timeout
        while True:
            remaining = deadline - time.time()
            if remaining <= 0:
                raise TimeoutError(f"no response to {method}")
            line = self._queue.get(timeout=remaining)
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                continue
            if message.get("method") is not None and "id" in message:
                self._send({"jsonrpc": "2.0", "id": message["id"],
                            "result": {"roots": []}})
                continue
            if message.get("id") == request_id:
                return message

    def probe(self):
        init = self.request("initialize", {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "hdb303-synthetic-client", "version": "1"},
        })
        self._send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        tools = self.request("tools/list", {})
        names = [
            t.get("name")
            for t in ((tools.get("result") or {}).get("tools") or [])
        ]
        protocol_only = bool(self.raw_stdout) and all(
            (lambda m: m.get("jsonrpc") == "2.0")(
                json.loads(line) if _is_json(line) else {}
            )
            for line in self.raw_stdout
        )
        return {
            "protocolVersion": (init.get("result") or {}).get("protocolVersion"),
            "serverInfo": (init.get("result") or {}).get("serverInfo"),
            "tools": names,
            "stdoutProtocolOnly": protocol_only,
            "frames": len(self.raw_stdout),
        }

    def close(self):
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait(timeout=5)


def _is_json(text):
    try:
        json.loads(text)
        return True
    except (json.JSONDecodeError, TypeError):
        return False


def write_receipt(path, info):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(info, indent=2, sort_keys=True) + "\n")


def main(argv=None):
    import argparse

    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--triple", default=None,
                        help="target triple to prove (default: host triple)")
    parser.add_argument("--work", default=None)
    parser.add_argument("--out", default=None,
                        help="receipt JSON (default: compat/evidence/hdb-303/amd64-exercise.json "
                             "when the triple is the host linux/amd64, else "
                             "<work>/receipt.json)")
    args = parser.parse_args(argv)

    host_triple = detect_host_triple()
    requested = args.triple or host_triple
    work = Path(args.work) if args.work else Path(
        tempfile.mkdtemp(prefix="hdb303-"))
    work.mkdir(parents=True, exist_ok=True)
    out = Path(args.out) if args.out else (
        REPO / "compat/evidence/hdb-303/amd64-exercise.json"
        if requested == host_triple == "x86_64-unknown-linux-gnu"
        else work / "receipt.json"
    )
    checks, commands, builds = [], [], {}

    def check(cid, ok, detail):
        checks.append({"id": cid,
                       "status": "PASS" if ok else "FAIL",
                       "detail": " ".join(str(detail).split())[:400]})
        print(f"HDB303-{'PASS' if ok else 'FAIL'} {cid} {checks[-1]['detail']}")

    def sh(cmd, **kw):
        commands.append(" ".join(str(c) for c in cmd))
        return run(cmd, **kw)

    info = {
        "task": "HDB-303",
        "generatedAt": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "requestedTriple": requested,
        "hostTriple": host_triple,
        "host": {
            "kernel": run(["uname", "-a"]).stdout.strip(),
            "machine": platform.machine(),
            "memAvailableKiB": mem_available_kib(),
            "head": sh(["git", "-C", str(REPO), "rev-parse", "HEAD"]).stdout.strip(),
        },
        "checks": checks,
        "commands": commands,
        "builds": builds,
        "notRun": [
            "plataformas ajenas a este host: NOT_RUN con puerta de triple "
            "(un cruce o QEMU no es prueba nativa)",
            "SDK npm (tarball HDB-284): NOT_RUN en este ejercicio; la sonda "
            "SDK aqui es el documento discover del binario instalado",
            "firma de produccion: inexistente; integridad por manifiesto "
            "SHA-256 + recibo build-once (HDB-283/291)",
        ],
    }

    # Native-only gate: never sell a cross/QEMU run as native proof.
    if requested != host_triple:
        check("native-triple-gate", False,
              f"requested {requested} != host {host_triple}; NOT_RUN "
              "(no native runner on this host; cross/QEMU do not count)")
        info["verdict"] = "NOT_RUN"
        write_receipt(out, info)
        print(f"HDB303 NOT_RUN receipt written to {out}")
        return 3
    available = mem_available_kib()
    if available is not None and available < MIN_AVAILABLE_KIB:
        check("memory-gate", False,
              f"MemAvailable {available} KiB < 20 GiB; waiting required")
        info["verdict"] = "NOT_RUN"
        write_receipt(out, info)
        print(f"HDB303 NOT_RUN receipt written to {out}")
        return 3

    status = sh(["git", "-C", str(REPO), "status", "--porcelain"]).stdout
    check("clean-tree", status.strip() == "",
          status.strip().splitlines()[0] if status.strip() else "clean")
    if status.strip():
        info["verdict"] = "FAIL"
        write_receipt(out, info)
        return 1

    target_dir = work / "cargo-target"
    cargo_env = {"CARGO_BUILD_JOBS": "2", "CARGO_TARGET_DIR": str(target_dir)}
    binary = target_dir / requested / "release" / "hodei-boards"
    prefix = work / "prefix"
    sentinel = work / "sentinel-project"
    try:
        # --- v1: build-once + package + install ----------------------------
        receipt1 = work / "receipt-v1.json"
        proc = sh([sys.executable, str(REPO / "scripts/build_once.py"),
                   "--repo", str(REPO), "--target", requested,
                   "--receipt", str(receipt1)], env_extra=cargo_env)
        check("build_v1", proc.returncode == 0,
              (proc.stdout.strip().splitlines() or [""])[-1] or proc.stderr[-200:])
        if proc.returncode != 0:
            raise RuntimeError(f"build v1 failed: {proc.stderr[-400:]}")
        v1 = json.loads(receipt1.read_text())
        pkg1, tar1 = work / "pkg-v1", work / "pkg-v1.tar.gz"
        proc = sh([sys.executable, str(REPO / "packaging/make_package.py"),
                   "--repo", str(REPO), "--binary", str(binary),
                   "--receipt", str(receipt1), "--out", str(pkg1),
                   "--tarball", str(tar1)])
        check("package_v1", proc.returncode == 0, proc.stdout.strip())
        if proc.returncode != 0:
            raise RuntimeError(f"package v1 failed: {proc.stderr[-400:]}")
        manifest1 = json.loads((pkg1 / "package-manifest.json").read_text())
        version_line = run([str(binary), "--version"]).stdout.strip()
        identity = VERSION_LINE.match(version_line)
        builds["v1"] = {
            "sourceSha": v1["source_sha"],
            "versionLine": version_line,
            "artifactSha256": v1["artifact"]["sha256"],
            "glibcRequired": v1["glibc_required"],
            "packageManifestSha256": sha256_file(pkg1 / "package-manifest.json"),
            "tarballSha256": sha256_file(tar1),
            "platform": manifest1.get("platform"),
            "versionLabel": manifest1["versionLabel"],
        }
        label1 = manifest1["versionLabel"]
        check("package_platform_stamp",
              (manifest1.get("platform") or {}).get("targetTriple") == requested,
              str(manifest1.get("platform")))

        proc = sh(["sh", str(REPO / "packaging/install.sh"), str(tar1), str(prefix)])
        current = os.readlink(prefix / "current") if (prefix / "current").is_symlink() else None
        check("install_v1", proc.returncode == 0 and current == f"versions/{label1}",
              f"rc={proc.returncode} current={current} err={proc.stderr.strip()[:160]}")
        if proc.returncode != 0:
            raise RuntimeError(f"install v1 failed: {proc.stderr[-400:]}")
        installed = prefix / "bin/hodei-boards"

        # --- Sentinel project (MCP cwd + uninstall witness) ----------------
        shutil.copytree(REPO / "compat/fixtures/minimal-project", sentinel)
        (sentinel / "SENTINEL.txt").write_text("proyecto centinela HDB-303\n")
        sentinel_before = snapshot(sentinel)

        # --- MCP probe over stdio (synthetic client, HDB-290 pattern) -----
        client = SyntheticMcpClient(installed, sentinel)
        try:
            probe = client.probe()
        finally:
            client.close()
        builds["mcp"] = probe
        check("mcp_initialize_and_tools",
              bool(probe["protocolVersion"]) and "task_list" in probe["tools"],
              f"protocol={probe['protocolVersion']} tools={len(probe['tools'])} "
              f"task_list={'task_list' in probe['tools']}")
        check("mcp_stdout_protocol_only", probe["stdoutProtocolOnly"],
              f"frames={probe['frames']}")

        # --- SDK surface: discovery document of the installed binary ------
        proc = run([str(installed), "capabilities", "discover", "--json"],
                   cwd=sentinel)
        sdk_detail = proc.stderr.strip()[:200]
        sdk_ok = False
        if proc.returncode == 0:
            try:
                doc = json.loads(proc.stdout)
                sdk_ok = (
                    doc.get("schemaVersion") == 1
                    and identity is not None
                    and doc.get("revision") == identity.group("revision")
                    and (doc.get("count") or 0) >= 1
                    and doc.get("count") == len(doc.get("capabilities") or [])
                )
                sdk_detail = (f"schema={doc.get('schemaVersion')} "
                              f"revision={doc.get('revision')} count={doc.get('count')}")
            except json.JSONDecodeError:
                sdk_detail = "discover output is not JSON"
        check("sdk_discover_document", sdk_ok, sdk_detail)

        # The MCP/SDK probes may legitimately write server state into the
        # project; the uninstall baseline is the post-probe snapshot.
        sentinel_before = snapshot(sentinel)

        # --- v2 (marker commit in a temp worktree): install + rollback ----
        v2src = work / "v2src"
        proc = sh(["git", "-C", str(REPO), "worktree", "add", "--detach",
                   str(v2src), "HEAD"])
        check("v2_worktree", proc.returncode == 0, proc.stderr.strip()[:160])
        if proc.returncode != 0:
            raise RuntimeError(f"worktree add failed: {proc.stderr[-400:]}")
        try:
            marker = v2src / "compat/evidence/hdb-303/.v2-marker"
            marker.parent.mkdir(parents=True, exist_ok=True)
            marker.write_text("segunda version para el ejercicio HDB-303\n")
            sh(["git", "-C", str(v2src), "add", "compat/evidence/hdb-303/.v2-marker"])
            proc = sh(["git", "-C", str(v2src),
                       "-c", "user.name=HDB-303 exercise",
                       "-c", "user.email=hdb303@example.invalid",
                       "commit", "-qm",
                       "chore(evidencia): marcador de segunda version (HDB-303)"])
            check("v2_marker_commit", proc.returncode == 0, proc.stderr.strip()[:160])
            receipt2 = work / "receipt-v2.json"
            proc = sh([sys.executable, str(REPO / "scripts/build_once.py"),
                       "--repo", str(v2src), "--target", requested,
                       "--receipt", str(receipt2)], env_extra=cargo_env)
            check("build_v2", proc.returncode == 0,
                  (proc.stdout.strip().splitlines() or [""])[-1] or proc.stderr[-200:])
            if proc.returncode != 0:
                raise RuntimeError(f"build v2 failed: {proc.stderr[-400:]}")
            v2 = json.loads(receipt2.read_text())
            pkg2 = work / "pkg-v2"
            proc = sh([sys.executable, str(REPO / "packaging/make_package.py"),
                       "--repo", str(REPO), "--binary", str(binary),
                       "--receipt", str(receipt2), "--out", str(pkg2)])
            check("package_v2", proc.returncode == 0, proc.stdout.strip())
            if proc.returncode != 0:
                raise RuntimeError(f"package v2 failed: {proc.stderr[-400:]}")
            manifest2 = json.loads((pkg2 / "package-manifest.json").read_text())
            builds["v2"] = {
                "sourceSha": v2["source_sha"],
                "artifactSha256": v2["artifact"]["sha256"],
                "packageManifestSha256": sha256_file(pkg2 / "package-manifest.json"),
                "versionLabel": manifest2["versionLabel"],
            }
            label2 = manifest2["versionLabel"]
            proc = sh(["sh", str(REPO / "packaging/install.sh"), str(pkg2), str(prefix)])
            current = os.readlink(prefix / "current") if (prefix / "current").is_symlink() else None
            check("install_v2_switches_current",
                  proc.returncode == 0 and current == f"versions/{label2}",
                  f"rc={proc.returncode} current={current}")
            proc = sh(["sh", str(REPO / "packaging/rollback.sh"), str(prefix), label1])
            current = os.readlink(prefix / "current") if (prefix / "current").is_symlink() else None
            check("rollback_to_nminus1",
                  proc.returncode == 0 and current == f"versions/{label1}",
                  f"rc={proc.returncode} current={current}")
        finally:
            run(["git", "-C", str(REPO), "worktree", "remove", "--force", str(v2src)])

        # --- Removal: uninstall owns only the prefix -----------------------
        (prefix / "keep-me.txt").write_text("fichero ajeno al instalador\n")
        proc = sh(["sh", str(REPO / "packaging/uninstall.sh"), str(prefix)])
        check("uninstall_removes_owned_only",
              proc.returncode == 0
              and not (prefix / "versions").exists()
              and not (prefix / "current").exists()
              and not (prefix / "current").is_symlink(),
              f"rc={proc.returncode} out={proc.stdout.strip()[:160]}")
        check("uninstall_preserves_sentinel_project",
              snapshot(sentinel) == sentinel_before
              and (prefix / "keep-me.txt").read_text() == "fichero ajeno al instalador\n",
              f"sentinel files={len(sentinel_before or {})}")
    except RuntimeError as exc:
        check("exercise_completed", False, str(exc)[:300])
    except Exception as exc:  # keep the receipt honest on unexpected breaks
        check("exercise_completed", False, f"{type(exc).__name__}: {exc}"[:300])

    passed = sum(1 for c in checks if c["status"] == "PASS")
    failed = [c["id"] for c in checks if c["status"] != "PASS"]
    info["verdict"] = "PASS" if checks and not failed else "FAIL"
    info["counts"] = {"passed": passed, "failed": len(failed), "total": len(checks)}
    info["workDir"] = str(work)
    write_receipt(out, info)
    print(f"HDB303 exercise triple={requested} verdict={info['verdict']} "
          f"{passed}/{len(checks)} checks PASS")
    print(f"receipt written to {out}")
    return 0 if info["verdict"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
