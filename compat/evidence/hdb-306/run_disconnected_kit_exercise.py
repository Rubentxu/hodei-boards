#!/usr/bin/env python3
"""Disconnected-kit export/reimport rehearsal (HDB-306, KUBE-31).

Live exercise, single reproducible command (see README.md):

1. Build the app image once from the build-once binary, publish
   app + maintenance images and the OCI chart by digest to a
   loopback source ``registry:2``, and export the disconnected
   kit with ``deploy/disconnected-kit/build_kit.py`` (OCI layout,
   CLI package, SDK tarball, texts, SPDX SBOM, signed
   ``kit-manifest.json`` + catalog metadata; ephemeral exercise
   signing key destroyed by the builder).
2. Verify the kit, then cut the source off: destroy the source
   registry and the local image tags. The OFFLINE phase runs
   under a dead proxy (127.0.0.1:9, NO_PROXY=loopback) with every
   destination loopback or a local file -- ``unshare -n`` is not
   permitted in this sandbox (probed and recorded), so the
   strict no-network proof is additionally repeated inside a
   ``podman run --network=none`` container.
3. Reimport the OCI layout into a NEW local registry, confirm
   every manifest digest is identical, run the kit negatives
   (tampered tarball, missing piece, tampered manifest, wrong
   trust root, altered catalog digest), re-verify inside the
   network-less container, then install from the reimported
   chart+image into an ephemeral kind cluster, seed a task, and
   prove basic recovery (rollout restart readback, uninstall
   keeping the PVC, reinstall on the existing claim, readback).
   The full backup/restore rehearsal is HDB-304's; not repeated.
4. Record the catalog decision (Artifact Hub / MCP Registry):
   nothing is registered -- no namespace control and no external
   credentials exist in this environment (AC2 red line). The
   KUBE-29 team certification (HDB-305) is cited, not redone.

Everything created here is destroyed in ``finally`` (kind
cluster, both registries, local tags, work dir unless
``--keep-work``/``--keep-kit``). Exit 0: no FAIL check and
cleanup verified. Exit 1: a check failed. Exit 2: a
prerequisite is missing.
"""

import argparse
import hashlib
import http.client
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
EVIDENCE_DEFAULT = Path(__file__).resolve().parent
CLUSTER = "hdb306"
CONTEXT = f"kind-{CLUSTER}"
NODE_CONTAINER = f"{CLUSTER}-control-plane"
SRC_REGISTRY = "hdb306-src-registry"
DST_REGISTRY = "hdb306-dst-registry"
REGISTRY_ALIAS = "registry"
REGISTRY_IMAGE = "docker.io/library/registry:2"
MAINT_BASE = "docker.io/library/python:3.12-slim"
APP_REPO = "hodei-boards/image"
MAINT_REPO = "hodei-boards/maintenance"
CHART_REPO = "charts/hodei-boards"
APP_TAG = "hdb306"
APP_NS = "hdb306-priv"
RELEASE = "boards"
FULLNAME = "boards-hodei-boards"
CLAIM = f"{FULLNAME}-data"
TASK_TITLE = "HDB-306 ensayo: tarea desde el kit reimportado"
MIN_MEM_AVAILABLE_KB = 20 * 1024 * 1024
DEAD_PROXY = {
    "http_proxy": "http://127.0.0.1:9",
    "https_proxy": "http://127.0.0.1:9",
    "HTTP_PROXY": "http://127.0.0.1:9",
    "HTTPS_PROXY": "http://127.0.0.1:9",
    "NO_PROXY": "127.0.0.1,localhost",
    "no_proxy": "127.0.0.1,localhost",
}

KIND_CONFIG = """kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
name: hdb306
networking:
  disableDefaultCNI: false
containerdConfigPatches:
- |-
  [plugins."io.containerd.grpc.v1.cri".registry.mirrors."registry:5000"]
    endpoint = ["http://registry:5000"]
"""


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def tail(text, limit=300):
    flat = " ".join((text or "").split())
    return flat[-limit:] if len(flat) <= limit else flat[-limit:]


def find_task_id(obj):
    if isinstance(obj, dict):
        value = obj.get("id")
        if isinstance(value, str) and value:
            return value
        for key in ("task", "data", "result"):
            found = find_task_id(obj.get(key))
            if found:
                return found
    return None


class Runner:
    def __init__(self, args):
        self.args = args
        self.evidence = Path(args.evidence_dir)
        self.evidence.mkdir(parents=True, exist_ok=True)
        self.work = Path(tempfile.mkdtemp(prefix="hdb306-"))
        self.checks = []
        self.commands = []
        self.host = {}
        self.phases = {}
        self.kubeconfig = self.work / "kubeconfig"
        self.src_port = free_port()
        self.dst_port = free_port()
        self.tunnel_port = free_port()
        self.tunnel_proc = None
        self.tunnel_log = None
        self.kit_dir = self.work / "kit"
        self.kit_tarball = self.work / "hodei-boards-kit.tar.gz"
        self.kit_summary = {}
        self.digests = {}
        self.chart_version = None
        self.local_tag = ""
        self.task_id = None
        self.pvc_uid = None
        self.cluster_created = False

    # -- plumbing -------------------------------------------------------------

    def env(self, extra=None):
        env = dict(os.environ)
        env["KUBECONFIG"] = str(self.kubeconfig)
        env["KIND_EXPERIMENTAL_PROVIDER"] = "podman"
        if extra:
            env.update(extra)
        return env

    def run(self, argv, timeout=300, env_extra=None, input_text=None,
            record=True, offline=False):
        argv = [str(a) for a in argv]
        if record:
            self.commands.append(" ".join(argv))
        env_extra = dict(env_extra or {})
        if offline:
            env_extra.update(DEAD_PROXY)
        try:
            proc = subprocess.run(
                argv, cwd=str(REPO), env=self.env(env_extra),
                input=input_text, stdout=subprocess.PIPE,
                stderr=subprocess.PIPE, text=True, timeout=timeout,
                check=False)
            return proc.returncode, proc.stdout, proc.stderr
        except subprocess.TimeoutExpired as exc:
            out = exc.stdout.decode(errors="replace") if exc.stdout else ""
            err = exc.stderr.decode(errors="replace") if exc.stderr else ""
            return 124, out, f"{err}\n<TIMEOUT after {timeout}s>"
        except OSError as exc:
            return 127, "", f"{exc}"

    def kubectl(self, *args, timeout=300, record=True, offline=False):
        return self.run(["kubectl", "--context", CONTEXT, *args],
                        timeout=timeout, record=record,
                        offline=offline)

    def helm(self, *args, timeout=600, offline=False):
        return self.run(["helm", *args], timeout=timeout,
                        offline=offline)

    def check(self, check_id, ac, ok, detail):
        self.checks.append({
            "id": check_id, "ac": ac,
            "status": "PASS" if ok else "FAIL", "detail": detail})
        print(f"{'PASS' if ok else 'FAIL'} [{ac}] {check_id}: {detail}",
              flush=True)
        return ok

    def prerequisites(self):
        bins = {name: shutil.which(name) for name in
                ("podman", "kind", "kubectl", "helm", "skopeo",
                 "cosign", "curl")}
        node24 = Path.home() / ".asdf/installs/nodejs/24.21.0/bin/node"
        binary = Path(self.args.binary)
        receipt = Path(self.args.build_receipt)
        missing = [n for n, p in bins.items() if not p]
        if not node24.is_file():
            missing.append("node24.21.0(~/.asdf)")
        if not binary.is_file():
            missing.append("binary")
        if not receipt.is_file():
            missing.append("build-receipt")
        self.host["tools"] = {k: (str(v) if v else None)
                              for k, v in bins.items()}
        self.host["node24"] = str(node24)
        if missing:
            print(f"PREREQUISITE MISSING: {', '.join(missing)}",
                  flush=True)
            return False
        return True

    def host_probe(self):
        mem_kb = None
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemAvailable:"):
                mem_kb = int(line.split()[1])
        _rc, kind_out, _e = self.run(["kind", "version"], timeout=60)
        _rc, helm_out, _e = self.run(["helm", "version", "--short"],
                                     timeout=60)
        _rc, podman_out, _e = self.run(["podman", "--version"],
                                       timeout=60)
        _rc, skopeo_out, _e = self.run(["skopeo", "--version"],
                                       timeout=60)
        _rc, cosign_out, _e = self.run(["cosign", "version"],
                                       timeout=60)
        ver = re.search(r"GitVersion:\s*(\S+)", cosign_out or "")
        _rc, sha_out, _e = self.run(["git", "rev-parse", "HEAD"],
                                    timeout=60)
        dirty = bool(self.run(["git", "status", "--porcelain"],
                              timeout=60)[1].strip())
        receipt = json.loads(Path(self.args.build_receipt).read_text())
        self.source_sha = receipt.get("source_sha") or sha_out.strip()
        self.binary_sha = sha256_file(self.args.binary)
        rc_c, out_c, err_c = self.run(
            ["python3", "deploy/helm/validate_chart.py"], timeout=900)
        combined = (out_c or "") + "\n" + (err_c or "")
        match = re.search(
            r"RESULT(?: BLOCKED)? passed=(\d+) failed=(\d+)", combined)
        chart = {"rc": rc_c,
                 "passed": int(match.group(1)) if match else None,
                 "failed": int(match.group(2)) if match else None}
        self.host.update({
            "memAvailableKb": mem_kb,
            "kind": kind_out.strip().splitlines()[0]
            if kind_out.strip() else "",
            "helm": helm_out.strip(),
            "podman": podman_out.strip(),
            "skopeo": skopeo_out.strip(),
            "cosign": ver.group(1) if ver else "",
            "gitHead": sha_out.strip(),
            "gitTreeDirtyAtStart": dirty,
            "binarySha256": self.binary_sha,
            "buildReceiptSha256":
                sha256_file(self.args.build_receipt),
            "chartValidation": chart,
        })
        ok = (mem_kb is not None and mem_kb >= MIN_MEM_AVAILABLE_KB
              and chart["rc"] == 0 and chart["failed"] == 0
              and receipt.get("profile") == "release"
              and receipt.get("dirty") is False)
        return self.check(
            "host_probe", "AC1", ok,
            f"MemAvailable={mem_kb} kB (threshold "
            f"{MIN_MEM_AVAILABLE_KB}); kind={self.host['kind']}; "
            f"helm={self.host['helm']}; skopeo={self.host['skopeo']}; "
            f"cosign={self.host['cosign']}; chartValidation rc="
            f"{chart['rc']} passed={chart['passed']} failed="
            f"{chart['failed']}; buildReceipt profile=release "
            f"dirty=False source={str(self.source_sha)[:12]}")

    # -- registries -------------------------------------------------------------

    def registries_conf_env(self, port):
        conf = self.work / f"registries-{port}.conf"
        conf.write_text(
            "[[registry]]\n"
            f'location = "127.0.0.1:{port}"\n'
            "insecure = true\n")
        return {"CONTAINERS_REGISTRIES_CONF": str(conf)}

    def registry_header_digest(self, port, repo_name, ref):
        try:
            conn = http.client.HTTPConnection("127.0.0.1", port,
                                              timeout=30)
            conn.request("GET", f"/v2/{repo_name}/manifests/{ref}",
                         headers={"Accept": "application/vnd.oci."
                                  "image.manifest.v1+json"})
            resp = conn.getresponse()
            resp.read()
            digest = resp.getheader("Docker-Content-Digest")
            conn.close()
            return digest
        except (OSError, http.client.HTTPException):
            return None

    def start_registry(self, container, port, on_kind_network=False):
        self.run(["podman", "rm", "-f", container], timeout=120)
        argv = ["podman", "run", "-d", "--name", container]
        if on_kind_network:
            argv += ["--network", "kind", "--network-alias",
                     REGISTRY_ALIAS]
        argv += ["-p", f"127.0.0.1:{port}:5000", REGISTRY_IMAGE]
        rc, _out, err = self.run(argv, timeout=300)
        healthy = False
        if rc == 0:
            deadline = time.time() + 120
            while time.time() < deadline and not healthy:
                try:
                    conn = http.client.HTTPConnection(
                        "127.0.0.1", port, timeout=3)
                    conn.request("GET", "/v2/")
                    resp = conn.getresponse()
                    resp.read()
                    conn.close()
                    healthy = resp.status == 200
                except (OSError, http.client.HTTPException):
                    pass
                if not healthy:
                    time.sleep(1)
        return rc == 0 and healthy, f"rc={rc} healthy={healthy} err={tail(err)}"

    def push_image(self, local_ref, repo_name, tag, port):
        env_extra = self.registries_conf_env(port)
        push_ref = f"127.0.0.1:{port}/{repo_name}:{tag}"
        self.run(["podman", "tag", local_ref, push_ref], timeout=120)
        rc, _out, err = self.run(
            ["podman", "push", "--tls-verify=false", push_ref],
            timeout=900, env_extra=env_extra)
        digest = self.registry_header_digest(port, repo_name, tag) \
            if rc == 0 else None
        return rc, push_ref, digest, tail(err)

    # -- source side --------------------------------------------------------------

    def build_app_image(self):
        pinned = ("docker.io/library/debian:trixie-slim"
                  "@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0")
        rc_exists, _o, _e = self.run(
            ["podman", "image", "exists", pinned], timeout=120)
        pull_detail = ""
        if rc_exists != 0:
            rc_pull, _o2, err2 = self.run(["podman", "pull", pinned],
                                          timeout=900)
            pull_detail = f"base pull rc={rc_pull} err={tail(err2)}; "
            if rc_pull != 0:
                return self.check(
                    "app_image_built", "AC1", False,
                    f"{pinned} base absent locally and pull failed: "
                    f"{pull_detail}")
        stage = Path(tempfile.mkdtemp(prefix="hdb306-stage-"))
        try:
            shutil.copy2(self.args.binary, stage / "hodei-boards")
            for src, name in (
                    (REPO / "deploy/oci/entrypoint.sh", "entrypoint.sh"),
                    (REPO / "LICENSE", "LICENSE"),
                    (REPO / "crates/hodei-boards/assets/web/NOTICE.md",
                     "NOTICE-web.md"),
                    (REPO / "crates/hodei-boards/assets/web/Geist-OFL.txt",
                     "Geist-OFL.txt")):
                shutil.copy2(src, stage / name)
            rev12 = str(self.source_sha)[:12]
            self.local_tag = f"localhost/hodei-boards:{APP_TAG}-{rev12}"
            rc, _out, err = self.run([
                "podman", "build", "-f", str(REPO / "deploy/oci/Dockerfile"),
                "--build-arg", "HODEI_BOARDS_VERSION=0.1.0",
                "--build-arg", f"SOURCE_REVISION={rev12}",
                "--pull=never", "-t", self.local_tag, str(stage),
            ], timeout=1200)
            return self.check(
                "app_image_built", "AC1", rc == 0,
                f"{pull_detail}podman build rc={rc} tag={self.local_tag} "
                f"binarySha256={self.binary_sha} err={tail(err)}"
                if rc == 0 else
                f"{pull_detail}podman build rc={rc} err={tail(err)}")
        finally:
            shutil.rmtree(stage, ignore_errors=True)

    def publish_source(self):
        ok_src, src_detail = self.start_registry(SRC_REGISTRY,
                                                 self.src_port)
        if not ok_src:
            return self.check("source_registry_start", "AC1", False,
                              src_detail)
        rc, push_ref, app_digest, err = self.push_image(
            self.local_tag, APP_REPO, APP_TAG, self.src_port)
        ok = rc == 0 and bool(app_digest)
        rc_exists, _o, _e = self.run(
            ["podman", "image", "exists", MAINT_BASE], timeout=120)
        maint_detail = ""
        if rc_exists != 0:
            rc_pull, _o2, err2 = self.run(["podman", "pull", MAINT_BASE],
                                          timeout=900)
            maint_detail = f"maint pull rc={rc_pull} err={tail(err2)}; "
            ok = ok and rc_pull == 0
        maint_digest = None
        if ok:
            rc_m, _pr, maint_digest, err_m = self.push_image(
                MAINT_BASE, MAINT_REPO, APP_TAG, self.src_port)
            maint_detail += (f"maint rc={rc_m} digest={maint_digest} "
                             f"err={err_m}")
            ok = rc_m == 0 and bool(maint_digest)
        chart_yaml = (REPO / "deploy/helm/hodei-boards/Chart.yaml") \
            .read_text(encoding="utf-8")
        match = re.search(r"^version:\s*(\S+)", chart_yaml, re.M)
        self.chart_version = match.group(1) if match else None
        chart_digest = None
        chart_detail = ""
        if ok and self.chart_version:
            dest = self.work / "charts"
            dest.mkdir(parents=True, exist_ok=True)
            rc_pkg, _op, err_pkg = self.helm(
                "package", str(REPO / "deploy/helm/hodei-boards"),
                "--destination", str(dest), timeout=300)
            tgz = dest / f"hodei-boards-{self.chart_version}.tgz"
            rc_push, out_push, err_push = (1, "", "package failed")
            if rc_pkg == 0 and tgz.is_file():
                rc_push, out_push, err_push = self.helm(
                    "push", "--plain-http", str(tgz),
                    f"oci://127.0.0.1:{self.src_port}/charts",
                    timeout=600)
            dm = re.search(r"Digest:\s*(sha256:[a-f0-9]{64})",
                           (out_push or "") + (err_push or ""))
            push_digest = dm.group(1) if dm else None
            chart_digest = self.registry_header_digest(
                self.src_port, CHART_REPO, str(self.chart_version)) \
                if rc_push == 0 else None
            chart_detail = (
                f"chart pkg rc={rc_pkg} err={tail(err_pkg)}; "
                f"push rc={rc_push} digest={push_digest}; "
                f"header={chart_digest}")
            ok = ok and chart_digest is not None \
                and chart_digest == push_digest
        self.digests = {"app": app_digest,
                        "maintenance": maint_digest,
                        "chart": chart_digest}
        self.phases["source"] = {
            "registry": f"127.0.0.1:{self.src_port}",
            "appPushRef": push_ref, "appDigest": app_digest,
            "maintDigest": maint_digest, "chartDigest": chart_digest,
            "chartVersion": self.chart_version}
        return self.check(
            "source_pieces_pushed_by_digest", "AC1", ok,
            f"source registry start: {src_detail}; app rc={rc} "
            f"digest={app_digest} err={err}; {maint_detail}; "
            f"{chart_detail}")

    def build_kit(self):
        rc, out, err = self.run([
            sys.executable,
            str(REPO / "deploy/disconnected-kit/build_kit.py"),
            "--binary", str(Path(self.args.binary)),
            "--build-receipt", str(Path(self.args.build_receipt)),
            "--source-registry", f"127.0.0.1:{self.src_port}",
            "--app-digest", str(self.digests.get("app")),
            "--maint-digest", str(self.digests.get("maintenance")),
            "--chart-digest", str(self.digests.get("chart")),
            "--chart-version", str(self.chart_version),
            "--kit-out", str(self.kit_dir),
            "--work-dir", str(self.work / "kitbuild"),
            "--tarball", str(self.kit_tarball),
        ], timeout=2400)
        summary = {}
        lines = [ln for ln in (out or "").splitlines() if ln.strip()]
        for idx in range(len(lines) - 1, -1, -1):
            if lines[idx].startswith("{"):
                try:
                    summary = json.loads("\n".join(lines[idx:]))
                    break
                except json.JSONDecodeError:
                    continue
        self.kit_summary = summary
        pieces = summary.get("pieces") or {}
        digests_match = all(
            (pieces.get(name) or {}).get("manifest_digest") ==
            self.digests.get(name)
            for name in ("app", "chart", "maintenance"))
        tarball_ok = self.kit_tarball.is_file() and \
            summary.get("tarballSha256") == sha256_file(self.kit_tarball)
        ok = rc == 0 and digests_match and tarball_ok and \
            summary.get("ephemeralKeyDestroyed") is True
        self.phases["kit"] = {
            "manifestSha256": summary.get("kitManifestSha256"),
            "tarballSha256": summary.get("tarballSha256"),
            "tarballBytes": self.kit_tarball.stat().st_size
            if self.kit_tarball.is_file() else None,
            "trustRootFingerprint":
                summary.get("trustRootFingerprint"),
            "ephemeralKeyDestroyed":
                summary.get("ephemeralKeyDestroyed"),
            "digests": self.digests,
            "signedSha256": summary.get("signedSha256"),
            "sbomSha256": summary.get("sbomSha256")}
        return self.check(
            "kit_built", "AC1", ok,
            f"build_kit rc={rc}; pieces digests match source="
            f"{digests_match}; tarball sha verified={tarball_ok}; "
            f"ephemeral key destroyed={summary.get('ephemeralKeyDestroyed')}; "
            f"manifest={summary.get('kitManifestSha256')} "
            f"err={tail(err)} out={tail(out, 200)}")

    def verify_kit(self, kit_path, offline=True, label="verify_kit_positive"):
        rc, out, err = self.run(
            [sys.executable,
             str(REPO / "deploy/disconnected-kit/verify_kit.py"),
             "--kit", str(kit_path)],
            timeout=600, offline=offline)
        return rc, out, err

    # -- offline phase -------------------------------------------------------------

    def offline_probes(self):
        rc_u, out_u, err_u = self.run(["unshare", "-n", "true"],
                                      timeout=60)
        rc_c, _oc, err_c = self.run(
            ["curl", "-sI", "--max-time", "5", "https://example.com/"],
            timeout=60, offline=True)
        unshare_detail = (f"unshare -n rc={rc_u} err={tail(err_u)}"
                          if rc_u != 0 else "unshare -n rc=0")
        self.phases["offlineMethod"] = {
            "method": "dead-proxy env (http_proxy/https_proxy="
                      "http://127.0.0.1:9, NO_PROXY=loopback) on every "
                      "offline subprocess + loopback/file destinations "
                      "only; strict rerun in podman --network=none "
                      "container (check verify_kit_network_none_container); "
                      "unshare -n probed and recorded (not permitted "
                      "in this sandbox if it fails)",
            "unshareNetRc": rc_u,
            "unshareNetDetail": tail(out_u + err_u),
            "deadProxyExternalCurlRc": rc_c,
            "deadProxyExternalCurlErr": tail(err_c, 200),
        }
        ok = rc_c != 0
        return self.check(
            "offline_method_probes", "AC1", ok,
            f"{unshare_detail}; dead-proxy curl https://example.com "
            f"rc={rc_c} (must fail) err={tail(err_c, 160)}; every "
            "offline destination below is 127.0.0.1 or a local file")

    def destroy_source(self):
        self.run(["podman", "rm", "-f", SRC_REGISTRY], timeout=120)
        for ref in (self.local_tag,
                    f"127.0.0.1:{self.src_port}/{APP_REPO}:{APP_TAG}",
                    f"127.0.0.1:{self.src_port}/{MAINT_REPO}:{APP_TAG}"):
            if ref:
                self.run(["podman", "rmi", "-f", ref], timeout=180)
        _rc, out_ps, _e = self.run(
            ["podman", "ps", "-a", "--filter",
             f"name={SRC_REGISTRY}", "--format", "{{.Names}}"],
            timeout=60)
        gone = SRC_REGISTRY not in (out_ps or "")
        return self.check(
            "source_destroyed_before_reimport", "AC1", gone,
            f"source registry {SRC_REGISTRY} removed and local push "
            f"tags removed before reimport; ps-filter={out_ps.strip()!r}")

    def create_cluster(self):
        self.run(["kind", "delete", "cluster", "--name", CLUSTER],
                 timeout=300)
        config_path = self.work / "kind-config.yaml"
        config_path.write_text(KIND_CONFIG)
        (self.evidence / "kind-config.yaml").write_text(KIND_CONFIG)
        rc, out, err = self.run([
            "kind", "create", "cluster", "--name", CLUSTER,
            "--config", str(config_path),
            "--kubeconfig", str(self.kubeconfig),
            "--wait", "180s",
        ], timeout=1200)
        self.cluster_created = rc == 0
        node_detail = ""
        if rc == 0:
            _r, nout, _e = self.kubectl(
                "get", "node", NODE_CONTAINER,
                "-o", "jsonpath={.status.nodeInfo.containerRuntimeVersion}"
                " unit={.status.nodeInfo.kubeletVersion}",
                timeout=120)
            node_detail = f"node={tail(nout)}"
        return self.check(
            "kind_create", "AC1", rc == 0,
            f"rc={rc} cluster={CLUSTER} provider=podman {node_detail} "
            f"out={tail(out)} err={tail(err)}")

    def reimport(self):
        ok_dst, dst_detail = self.start_registry(
            DST_REGISTRY, self.dst_port, on_kind_network=True)
        if not ok_dst:
            return self.check("dest_registry_start", "AC1", False,
                              dst_detail)
        manifest = json.loads(
            (self.kit_dir / "kit-manifest.json").read_text())
        oci = manifest["pieces"]["oci"]
        layout = self.kit_dir / "oci-layout"
        specs = [
            ("app", APP_REPO, None),
            ("maintenance", MAINT_REPO, None),
            ("chart", CHART_REPO, str(self.chart_version)),
        ]
        details = []
        ok = True
        headers = {}
        for name, repo_name, tag in specs:
            piece = oci[name]
            dest_ref = f"{repo_name}:{tag}" if tag \
                else f"{repo_name}@{piece['manifest_digest']}"
            rc, _out, err = self.run([
                "skopeo", "copy", "--dest-tls-verify=false",
                f"oci:{layout}:{piece['layout_tag']}",
                f"docker://127.0.0.1:{self.dst_port}/{dest_ref}",
            ], timeout=1200, offline=True)
            header = self.registry_header_digest(
                self.dst_port, repo_name,
                tag or piece["manifest_digest"]) if rc == 0 else None
            headers[name] = header
            match = header == piece["manifest_digest"]
            ok = ok and rc == 0 and match
            details.append(f"{name} rc={rc} dest={dest_ref} "
                           f"header={header} match={match} "
                           f"err={tail(err, 160)}")
        self.phases["reimport"] = {
            "destRegistry": f"127.0.0.1:{self.dst_port}",
            "headers": headers, "digests": self.digests}
        return self.check(
            "reimport_to_new_registry_digests_match", "AC1", ok,
            f"dest registry: {dst_detail}; " + "; ".join(details))

    # -- negatives ---------------------------------------------------------------

    def kit_copy_hardlinks(self, name):
        dest = self.work / name
        rc, _out, err = self.run(["cp", "-al", str(self.kit_dir),
                                  str(dest)], timeout=600)
        if rc != 0:
            raise RuntimeError(f"cp -al failed rc={rc}: {err}")
        return dest

    def replace_file(self, kit_copy, rel, data):
        target = kit_copy / rel
        target.unlink()
        target.write_bytes(data)

    def negatives(self):
        manifest = json.loads(
            (self.kit_dir / "kit-manifest.json").read_text())
        signed = manifest["pieces"]["signed"]
        sdk_rel = signed["sdk"]["file"]
        cli_rel = signed["cli"]["file"]
        results = {}

        def expect(check_id, mutate, expected_reasons):
            copy = self.kit_copy_hardlinks(check_id)
            try:
                mutate(copy)
                rc, out, err = self.verify_kit(copy)
                reason = None
                m = re.search(r"reason=([a-z0-9-]+)", err or "")
                if m:
                    reason = m.group(1)
                ok = rc == 1 and reason in expected_reasons
                results[check_id] = {"rc": rc, "reason": reason,
                                     "err": tail(err, 240)}
                return self.check(
                    check_id, "AC1", ok,
                    f"verify rc={rc} reason={reason} expected="
                    f"{sorted(expected_reasons)} err={tail(err, 200)}")
            finally:
                shutil.rmtree(copy, ignore_errors=True)

        def tamper_sdk(copy):
            path = copy / sdk_rel
            data = bytearray(path.read_bytes())
            data[0] ^= 0xFF
            self.replace_file(copy, sdk_rel, bytes(data))

        def missing_cli(copy):
            (copy / cli_rel).unlink()

        def tamper_manifest(copy):
            rel = "kit-manifest.json"
            text = (copy / rel).read_text().replace(
                '"product": "hodei-boards"',
                '"product": "hodei-boardx"', 1)
            self.replace_file(copy, rel, text.encode())

        def wrong_root(copy):
            other_dir = self.work / "otherkey"
            other_dir.mkdir(parents=True, exist_ok=True)
            env = dict(os.environ)
            env.setdefault("COSIGN_PASSWORD", "")
            subprocess.run(
                ["cosign", "generate-key-pair", "--output-key-prefix",
                 str(other_dir / "cosign")], env=env,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                timeout=120, check=False)
            pub = (other_dir / "cosign.pub").read_bytes()
            self.replace_file(copy, "trust-root.pub", pub)

        def altered_catalog(copy):
            rel = "catalog-metadata.json"
            catalog = json.loads((copy / rel).read_text())
            digest = catalog["artifacts"]["appImage"][
                "manifest_digest"]
            flipped = "sha256:" + ("0" if digest[7] != "0" else "1") \
                + digest[8:]
            catalog["artifacts"]["appImage"][
                "manifest_digest"] = flipped
            self.replace_file(
                copy, rel,
                (json.dumps(catalog, indent=2, sort_keys=True)
                 + "\n").encode())

        expect("neg_tampered_sdk_tarball", tamper_sdk,
               {"digest-mismatch"})
        expect("neg_missing_cli_piece", missing_cli,
               {"piece-missing"})
        expect("neg_tampered_kit_manifest_signature",
               tamper_manifest, {"signature-invalid"})
        expect("neg_wrong_trust_root", wrong_root,
               {"root-fingerprint-mismatch"})
        expect("neg_altered_catalog_digest", altered_catalog,
               {"digest-mismatch", "catalog-digest-mismatch"})
        self.phases["negatives"] = results

    def verify_in_network_none_container(self):
        # The kit arrives over stdin as a tar stream (bind-mounting
        # the sandbox /tmp workdir into rootless podman is denied);
        # cosign is a single-file bind mount from /usr.
        cosign_bin = shutil.which("cosign")
        probe = (
            "import urllib.request,sys\n"
            "try:\n"
            "    urllib.request.urlopen('https://example.com',"
            " timeout=4)\n"
            "    print('EXTERNAL_OK')\n"
            "except Exception as e:\n"
            "    print('EXTERNAL_FAILED', type(e).__name__)\n")
        rc_p, out_p, err_p = self.run(
            ["podman", "run", "--rm", "--pull=never",
             "--network=none", MAINT_BASE,
             "python3", "-c", probe], timeout=180)
        external_failed = "EXTERNAL_FAILED" in (out_p or "")
        self.commands.append(
            "tar -cf - -C <work> kit | podman run --rm -i "
            "--pull=never --network=none "
            "-v /usr/bin/cosign:/usr/local/bin/cosign:ro "
            f"{MAINT_BASE} sh -c 'mkdir -p /tmp/k && tar -xf - "
            "-C /tmp/k && python3 /tmp/k/kit/verify_kit.py "
            "--kit /tmp/k/kit --cosign /usr/local/bin/cosign'")
        tar_proc = subprocess.Popen(
            ["tar", "-cf", "-", "-C", str(self.work), "kit"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        podman_proc = subprocess.Popen(
            ["podman", "run", "--rm", "-i", "--pull=never",
             "--network=none",
             "-v", f"{cosign_bin}:/usr/local/bin/cosign:ro",
             MAINT_BASE, "sh", "-c",
             "mkdir -p /tmp/k && tar -xf - -C /tmp/k && "
             "python3 /tmp/k/kit/verify_kit.py "
             "--kit /tmp/k/kit "
             "--cosign /usr/local/bin/cosign"],
            stdin=tar_proc.stdout, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True)
        tar_proc.stdout.close()
        out, err = podman_proc.communicate(timeout=1200)
        tar_proc.wait(timeout=120)
        rc = podman_proc.returncode
        ok = external_failed and rc == 0 and "HDB306-KIT-PASS" in out
        self.phases["networkNoneContainer"] = {
            "probeRc": rc_p, "probeOut": tail(out_p, 200),
            "externalFailed": external_failed,
            "verifyRc": rc, "verifyOut": tail(out, 300),
            "verifyErr": tail(err, 300)}
        return self.check(
            "verify_kit_network_none_container", "AC1", ok,
            f"--network=none probe rc={rc_p} external_failed="
            f"{external_failed} ({tail(out_p,120)}); verify rc={rc} "
            f"pass={'HDB306-KIT-PASS' in out} err={tail(err,200)}")

    # -- install from the reimported pieces ------------------------------------------

    def dst_chart_ref(self):
        return f"oci://127.0.0.1:{self.dst_port}/charts/hodei-boards"

    def node_image_ref(self):
        return f"{REGISTRY_ALIAS}:5000/{APP_REPO}@{self.digests.get('app')}"

    def helm_install_argv(self, bootstrap, existing_claim=None):
        argv = ["install", RELEASE, self.dst_chart_ref(),
                "--plain-http", "--version", str(self.chart_version),
                "-n", APP_NS,
                "--set", f"image.repository={REGISTRY_ALIAS}:5000/{APP_REPO}",
                "--set-string",
                f"image.digest={self.digests.get('app')}",
                "--set", f"bootstrap={str(bootstrap).lower()}",
                "--wait", "--timeout=300s"]
        if existing_claim:
            argv += ["--set",
                     f"persistence.existingClaim={existing_claim}"]
        return argv

    def rollout_ready(self, timeout_s=600):
        rc, out, err = self.kubectl(
            "rollout", "status", f"deployment/{FULLNAME}", "-n", APP_NS,
            f"--timeout={timeout_s}s", timeout=timeout_s + 120,
            offline=True)
        return rc == 0, f"rc={rc} out={tail(out)} err={tail(err)}"

    def deployment_image(self):
        rc, out, _e = self.kubectl(
            "get", "deployment", FULLNAME, "-n", APP_NS,
            "-o", "jsonpath={.spec.template.spec.containers[0].image}",
            timeout=120, record=False, offline=True)
        return out.strip() if rc == 0 else ""

    def pvc_uid_of(self, claim):
        rc, out, _e = self.kubectl(
            "get", "pvc", claim, "-n", APP_NS,
            "-o", "jsonpath={.metadata.uid}", timeout=120,
            record=False, offline=True)
        return out.strip() if rc == 0 else ""

    def http_tunnel(self, method, path, body=None, timeout=30):
        conn = http.client.HTTPConnection("localhost",
                                          self.tunnel_port,
                                          timeout=timeout)
        payload = json.dumps(body) if body is not None else None
        headers = {"Content-Type": "application/json"} if payload else {}
        conn.request(method, path, body=payload, headers=headers)
        resp = conn.getresponse()
        data = resp.read().decode(errors="replace")
        conn.close()
        return resp.status, data

    def tunnel_up(self, timeout_s=180):
        self.tunnel_down()
        self.tunnel_port = free_port()
        self.tunnel_log = open(self.work / "port-forward.log", "ab")
        self.tunnel_proc = subprocess.Popen(
            ["kubectl", "--context", CONTEXT, "port-forward",
             "-n", APP_NS, f"svc/{FULLNAME}",
             f"{self.tunnel_port}:6420"],
            cwd=str(REPO), env=self.env(DEAD_PROXY),
            stdout=self.tunnel_log, stderr=subprocess.STDOUT)
        self.commands.append(
            f"kubectl --context {CONTEXT} port-forward -n {APP_NS} "
            f"svc/{FULLNAME} {self.tunnel_port}:6420 (detached; "
            "/readyz gated; dead-proxy env)")
        deadline = time.time() + timeout_s
        while time.time() < deadline:
            try:
                status, _body = self.http_tunnel("GET", "/readyz",
                                                 timeout=5)
                if status == 200:
                    return True
            except (OSError, http.client.HTTPException):
                pass
            if self.tunnel_proc.poll() is not None:
                return False
            time.sleep(1)
        return False

    def tunnel_down(self):
        if self.tunnel_proc is not None:
            self.tunnel_proc.terminate()
            try:
                self.tunnel_proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.tunnel_proc.kill()
            self.tunnel_proc = None
        if self.tunnel_log is not None:
            self.tunnel_log.close()
            self.tunnel_log = None

    def read_task_title(self):
        status, body = self.http_tunnel(
            "GET", f"/api/tasks/{self.task_id}", timeout=30)
        title = None
        if status == 200:
            obj = json.loads(body)
            task = obj.get("task") if isinstance(obj, dict) else None
            title = (task or obj).get("title") \
                if isinstance(task or obj, dict) else None
        return status, title

    def install_and_seed(self):
        self.kubectl("create", "ns", APP_NS, timeout=120, offline=True)
        self.kubectl(
            "label", "ns", APP_NS,
            "pod-security.kubernetes.io/enforce=restricted",
            "pod-security.kubernetes.io/audit=restricted",
            "pod-security.kubernetes.io/warn=restricted",
            timeout=120, offline=True)
        pulled_dir = self.work / "pulled-chart"
        pulled_dir.mkdir(parents=True, exist_ok=True)
        rc_pull, out_pull, err_pull = self.helm(
            "pull", "--plain-http", self.dst_chart_ref(),
            "--version", str(self.chart_version),
            "--destination", str(pulled_dir), timeout=600,
            offline=True)
        dm = re.search(r"Digest:\s*(sha256:[a-f0-9]{64})",
                       (out_pull or "") + (err_pull or ""))
        pull_digest = dm.group(1) if dm else None
        rc, out, err = self.helm(*self.helm_install_argv(True),
                                 timeout=900, offline=True)
        ready, rdetail = (False, "install failed") if rc != 0 \
            else self.rollout_ready()
        image = self.deployment_image()
        self.pvc_uid = self.pvc_uid_of(CLAIM)
        install_ok = (rc == 0 and rc_pull == 0
                      and pull_digest == self.digests.get("chart")
                      and ready and image == self.node_image_ref()
                      and bool(self.pvc_uid))
        self.check(
            "install_from_reimported_oci", "AC1", install_ok,
            f"helm pull rc={rc_pull} digest={pull_digest} expected="
            f"{self.digests.get('chart')}; helm install (reimported "
            f"chart+image by digest, dead proxy) rc={rc}; rollout "
            f"{rdetail}; image={image} expected={self.node_image_ref()}; "
            f"pvc uid={self.pvc_uid} err={tail(err,160)}")
        if not install_ok:
            return False
        seeded = False
        title = None
        status = None
        if self.tunnel_up():
            try:
                status, body = self.http_tunnel("GET", "/healthz")
                status2, body2 = self.http_tunnel(
                    "POST", "/api/tasks", {
                        "title": TASK_TITLE,
                        "description": "Creada desde el kit "
                                       "reimportado (HDB-306)",
                        "acceptanceCriteriaItems": [{
                            "text": "La tarea se relee tras "
                                    "recuperar",
                            "checked": False}]})
                self.task_id = find_task_id(json.loads(body2)) \
                    if status2 in (200, 201) else None
                if self.task_id:
                    status, title = self.read_task_title()
                    seeded = status == 200 and title == TASK_TITLE
            except (OSError, http.client.HTTPException,
                    json.JSONDecodeError):
                seeded = False
            finally:
                self.tunnel_down()
        self.phases["install"] = {
            "chartPullDigest": pull_digest, "deploymentImage": image,
            "pvcUid": self.pvc_uid, "taskId": self.task_id,
            "seededTitle": title}
        return self.check(
            "seed_task_from_reimported_install", "AC1", seeded,
            f"port-forward /readyz; POST /api/tasks -> id={self.task_id}; "
            f"GET readback status={status} title={title!r}")

    def basic_recovery(self):
        ok_restart = False
        detail_restart = "not attempted"
        if self.task_id:
            rc, _o, err = self.kubectl(
                "rollout", "restart", f"deployment/{FULLNAME}",
                "-n", APP_NS, timeout=120, offline=True)
            ready, rdetail = self.rollout_ready() if rc == 0 \
                else (False, f"restart rc={rc} err={tail(err)}")
            title = None
            if ready and self.tunnel_up():
                try:
                    _s, title = self.read_task_title()
                except (OSError, http.client.HTTPException,
                        json.JSONDecodeError):
                    title = None
                finally:
                    self.tunnel_down()
            ok_restart = rc == 0 and ready and title == TASK_TITLE
            detail_restart = (f"rollout restart rc={rc}; {rdetail}; "
                              f"task readback title={title!r}")
        self.check("basic_recovery_rollout_restart_readback", "AC1",
                   ok_restart, detail_restart)
        ok_reinstall = False
        detail_reinstall = "not attempted"
        if self.task_id and ok_restart:
            rc_u, _ou, err_u = self.helm(
                "uninstall", RELEASE, "-n", APP_NS, timeout=300,
                offline=True)
            uid_after = self.pvc_uid_of(CLAIM)
            kept = bool(uid_after) and uid_after == self.pvc_uid
            rc_i, _oi, err_i = (1, "", "uninstall failed")
            ready2, rdetail2 = (False, "")
            title2 = None
            if rc_u == 0 and kept:
                rc_i, _oi, err_i = self.helm(
                    *self.helm_install_argv(
                        False, existing_claim=CLAIM),
                    timeout=900, offline=True)
                if rc_i == 0:
                    ready2, rdetail2 = self.rollout_ready()
                if ready2 and self.tunnel_up():
                    try:
                        _s, title2 = self.read_task_title()
                    except (OSError, http.client.HTTPException,
                            json.JSONDecodeError):
                        title2 = None
                    finally:
                        self.tunnel_down()
            ok_reinstall = (rc_u == 0 and kept and rc_i == 0 and ready2
                            and title2 == TASK_TITLE)
            detail_reinstall = (
                f"uninstall rc={rc_u}; pvc kept same uid={kept} "
                f"({uid_after}); reinstall existingClaim rc={rc_i}; "
                f"{rdetail2}; task readback title={title2!r} "
                f"err={tail(err_u + err_i, 160)}")
        return self.check(
            "basic_recovery_reinstall_existing_claim_readback", "AC1",
            ok_reinstall, detail_reinstall)

    # -- catalog decision (AC2) -------------------------------------------------------

    def catalog_checks(self):
        eligibility = REPO / "deploy/disconnected-kit/catalog/eligibility.md"
        text = eligibility.read_text(encoding="utf-8") \
            if eligibility.is_file() else ""
        mentions = ("HDB-305" in text and "KUBE-29" in text
                    and "NO registrar" in text
                    and "namespace" in text)
        self.check(
            "catalog_eligibility_evaluated", "AC2", mentions,
            f"eligibility.md present={eligibility.is_file()} cites "
            f"KUBE-29/HDB-305={"KUBE-29" in text} decision NO "
            f"registrar={"NO registrar" in text} namespace control="
            f"{'namespace' in text}")
        catalog = {}
        catalog_path = self.kit_dir / "catalog-metadata.json"
        if catalog_path.is_file():
            catalog = json.loads(catalog_path.read_text())
        listings = catalog.get("catalogListings") or {}
        no_creds_env = not any(
            key in os.environ for key in
            ("ARTIFACTHUB_TOKEN", "MCP_PUBLISHER_TOKEN",
             "GITHUB_TOKEN", "GH_TOKEN", "NPM_TOKEN"))
        publisher_missing = shutil.which("mcp-publisher") is None
        decision_ok = (
            str(listings.get("artifactHub", "")).startswith(
                "NOT_REGISTERED")
            and str(listings.get("mcpRegistry", "")).startswith(
                "NOT_REGISTERED")
            and no_creds_env and publisher_missing)
        self.phases["catalogDecision"] = {
            "listings": listings, "noExternalCredsInEnv": no_creds_env,
            "mcpPublisherAbsent": publisher_missing,
            "decision": "NOT_REGISTERED (both); registration NOT_RUN"}
        return self.check(
            "decision_no_registration_without_namespace_control",
            "AC2", decision_ok,
            f"catalog listings={listings}; external creds in env="
            f"{not no_creds_env} (must be False); mcp-publisher on "
            f"PATH={shutil.which('mcp-publisher')}; AC2 red line: "
            "nothing registered without proved namespace control")

    def kube29_cited(self):
        path = REPO / "compat/evidence/hdb-305/receipt.json"
        ok = False
        detail = "hdb-305 receipt missing"
        if path.is_file():
            receipt = json.loads(path.read_text())
            result = receipt.get("result") or {}
            ok = result.get("checksFail") == 0 and \
                (result.get("checksTotal") or 0) >= 100
            detail = (f"HDB-305 receipt result={result}; team-service "
                      "certification (KUBE-29) delivered there, cited "
                      "by eligibility.md/catalog metadata, not redone")
        return self.check("kube29_certification_cited", "AC2", ok,
                          detail)

    def save_evidence_copies(self):
        for rel in ("catalog-metadata.json", "kit-manifest.json",
                    "kit-manifest.json.bundle.json", "trust-root.pub",
                    "trust-root.json"):
            src = self.kit_dir / rel
            if src.is_file():
                shutil.copy2(src, self.evidence / rel)
        return (self.evidence / "kit-manifest.json").is_file()

    # -- cleanup and receipt -------------------------------------------------------------

    def cleanup(self):
        self.tunnel_down()
        self.run(["kind", "delete", "cluster", "--name", CLUSTER],
                 timeout=600)
        _rc, clusters_out, _e = self.run(["kind", "get", "clusters"],
                                         timeout=120)
        self.run(["podman", "rm", "-f", SRC_REGISTRY, DST_REGISTRY],
                 timeout=180)
        for ref in (self.local_tag,
                    f"127.0.0.1:{self.src_port}/{APP_REPO}:{APP_TAG}",
                    f"127.0.0.1:{self.src_port}/{MAINT_REPO}:{APP_TAG}"):
            if ref:
                self.run(["podman", "rmi", "-f", ref], timeout=180)
        _rc2, ps_out, _e2 = self.run(
            ["podman", "ps", "-a", "--filter", "name=hdb306",
             "--format", "{{.Names}}"], timeout=120)
        clusters_gone = CLUSTER not in (clusters_out or "")
        containers_gone = "hdb306" not in (ps_out or "")
        if self.args.keep_kit:
            dest = Path(self.args.keep_kit)
            if dest.exists():
                shutil.rmtree(dest)
            shutil.copytree(self.kit_dir, dest)
            shutil.copy2(self.kit_tarball,
                         Path(str(dest) + ".tar.gz"))
        if not (self.args.keep_work or self.args.keep_kit):
            shutil.rmtree(self.work, ignore_errors=True)
        else:
            self.phases["keptWorkDir"] = str(self.work)
        return self.check(
            "cleanup_verified", "AC1",
            clusters_gone and containers_gone,
            f"kind clusters after delete: {clusters_out.strip()!r}; "
            f"podman ps name=hdb306: {ps_out.strip()!r}; work "
            f"kept={bool(self.args.keep_work or self.args.keep_kit)}")

    def finish(self):
        passed = sum(1 for c in self.checks if c["status"] == "PASS")
        failed = sum(1 for c in self.checks if c["status"] == "FAIL")
        ac1_fail = [c["id"] for c in self.checks
                    if c["ac"] == "AC1" and c["status"] == "FAIL"]
        ac2_fail = [c["id"] for c in self.checks
                    if c["ac"] == "AC2" and c["status"] == "FAIL"]
        receipt = {
            "task": "HDB-306",
            "title": "Kit desconectado y catalogo de comunidad "
                     "(KUBE-31)",
            "sourceSha": getattr(self, "source_sha", None),
            "binary": {"sha256": getattr(self, "binary_sha", None),
                       "versionLine": "hodei-boards 0.1.0 "
                                      "(revision "
                                      f"{str(getattr(self,'source_sha',''))[:12]}, "
                                      "profile release)"},
            "checks": self.checks,
            "commands": self.commands,
            "host": self.host,
            "phases": self.phases,
            "kit": {
                "manifestSha256": self.phases.get("kit", {}).get(
                    "manifestSha256"),
                "tarballSha256": self.phases.get("kit", {}).get(
                    "tarballSha256"),
                "digests": self.digests,
                "chartVersion": self.chart_version,
                "trustRootFingerprint": self.phases.get(
                    "kit", {}).get("trustRootFingerprint"),
                "note": "Kit directory/tarball generated in the "
                        "runner workdir and NOT versioned in git; "
                        "evidence copies of catalog-metadata.json, "
                        "kit-manifest.json (+bundle) and trust-root "
                        "(public only) are in this directory.",
            },
            "notRun": [
                "Artifact Hub registration: NOT_RUN (decision "
                "NO registrar; no account/namespace control, see "
                "deploy/disconnected-kit/catalog/eligibility.md)",
                "MCP Registry registration/announcement: NOT_RUN "
                "(no proved namespace control and no public remote "
                "URL; KUBE-29 certification exists via HDB-305)",
                "Production trust root (KMS/keyless OIDC): NOT_RUN; "
                "kit root is ephemeral exercise key, destroyed",
                "Full backup/restore recovery (HDB-299 job): NOT_RUN "
                "here by design (exercised in HDB-304); basic "
                "recovery = restart + reinstall on existing claim",
                "Flux reconciliation, CSI NodePublish, NetworkPolicy "
                "enforcement by CNI: NOT_RUN (same honest limits as "
                "HDB-304/305; kind local-path/kindnetd only)",
                "External OCI registry publish: NOT_RUN; source and "
                "destination registries are loopback laboratory "
                "registry:2 instances",
                "Windows/macOS: NOT_RUN (no host)",
            ],
            "result": {
                "AC1": "PASS" if not ac1_fail else f"FAIL {ac1_fail}",
                "AC2": "PASS" if not ac2_fail else f"FAIL {ac2_fail}",
                "checksPass": passed, "checksFail": failed,
                "checksTotal": len(self.checks),
            },
        }
        out_path = self.evidence / "receipt.json"
        out_path.write_text(
            json.dumps(receipt, indent=2, sort_keys=True) + "\n",
            encoding="utf-8")
        print(f"RECEIPT {out_path} pass={passed} fail={failed} "
              f"total={len(self.checks)}", flush=True)
        return failed == 0


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__.splitlines()[0])
    parser.add_argument("--binary", required=True)
    parser.add_argument("--build-receipt", required=True)
    parser.add_argument("--evidence-dir",
                        default=str(EVIDENCE_DEFAULT))
    parser.add_argument("--keep-work", action="store_true")
    parser.add_argument("--keep-kit", default=None,
                        help="copy the generated kit (and tarball) "
                             "to this path before cleanup")
    args = parser.parse_args(argv)
    runner = Runner(args)
    if not runner.prerequisites():
        return 2
    ok = True
    try:
        ok = runner.host_probe() and ok
        ok = runner.build_app_image() and ok
        if runner.checks[-1]["status"] == "PASS":
            ok = runner.publish_source() and ok
        if runner.checks[-1]["status"] == "PASS":
            ok = runner.build_kit() and ok
        if runner.checks[-1]["status"] == "PASS":
            rc, out, err = runner.verify_kit(runner.kit_dir)
            ok = runner.check(
                "verify_kit_positive_dead_proxy", "AC1",
                rc == 0 and "HDB306-KIT-PASS" in out,
                f"rc={rc} out={tail(out,300)} err={tail(err,200)}"
            ) and ok
            runner.save_evidence_copies()
        if runner.checks[-1]["status"] == "PASS":
            ok = runner.create_cluster() and ok
        if runner.checks[-1]["status"] == "PASS":
            ok = runner.offline_probes() and ok
            ok = runner.destroy_source() and ok
            ok = runner.reimport() and ok
        if runner.checks[-1]["status"] == "PASS":
            runner.negatives()
            ok = runner.verify_in_network_none_container() and ok
        if runner.checks[-1]["status"] == "PASS":
            seeded = runner.install_and_seed()
            ok = seeded and ok
            recovery_ok = runner.basic_recovery() and seeded
            ok = recovery_ok and ok
        runner.catalog_checks()
        runner.kube29_cited()
    finally:
        try:
            runner.cleanup()
        except Exception as exc:  # cleanup failure must surface
            print(f"CLEANUP ERROR: {exc!r}", flush=True)
            ok = False
    finished = runner.finish()
    return 0 if (ok and finished) else 1


if __name__ == "__main__":
    sys.exit(main())





