#!/usr/bin/env python3
"""Ephemeral Kubernetes private-edition promotion rehearsal (HDB-304).

Live exercise on an ephemeral kind cluster ``hdb304`` (Podman
provider) with a local ``registry:2``: build the app image once from
the build-once binary, publish it by digest, package the Helm chart
and publish/pull it as an OCI artifact, install from the OCI chart
into a fresh namespace, seed a task, run the promotion gate from
``deploy/promotion/`` against the live cluster snapshot (positive
verdict), replay every denial (wrong digest, cluster-admin binding,
missing/mis-targeted NetworkPolicy, missing or mismatched storage
evidence, --strict), render the pinned Flux example, then prove
recovery with the HDB-299 maintenance Job (backup, host-side
AES-256-GCM encryption, restore to a new PVC, reconcile before
writing), roll the release back, uninstall it keeping the PVCs, and
destroy everything created here.

Reuses, without modifying: the HDB-297/301 kind+registry harness
patterns and the HDB-299 ``deploy/backup-job/`` mechanism. The
upgrade/rollback trial itself is HDB-301's and is not repeated;
here rollback is only the guide's revert step after recovery.

  CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$PWD/target" \\
    python3 scripts/build_once.py \\
    --expect-sha "$(git rev-parse HEAD)" --receipt target/hdb279-receipt.json
  python3 compat/evidence/hdb-304/run_promotion_exercise.py \\
    --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \\
    --build-receipt target/hdb279-receipt.json

Exit 0: every check PASS and cleanup verified. Exit 1: failure
(cleanup still ran and is recorded).
"""

import argparse
import hashlib
import http.client
import importlib.util
import io
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
EVIDENCE_DEFAULT = Path(__file__).resolve().parent
JOB_DIR = REPO / "deploy" / "backup-job"
PROMOTION_DIR = REPO / "deploy" / "promotion"
CLUSTER = "hdb304"
CONTEXT = f"kind-{CLUSTER}"
NODE_CONTAINER = f"{CLUSTER}-control-plane"
REGISTRY_CONTAINER = "hdb304-registry"
REGISTRY_ALIAS = "registry"
REGISTRY_REPO = "hodei-boards/image"
CHART_REPO = "charts/hodei-boards"
MAINT_REPO = "hodei-boards/maintenance"
REGISTRY_IMAGE = "docker.io/library/registry:2"
MAINT_BASE_IMAGE = "docker.io/library/python:3.12-slim"
APP_IMAGE_TAG = "hdb304"
APP_NS = "hdb304-priv"
RELEASE = "boards"
FULLNAME = "boards-hodei-boards"
ORIG_CLAIM = f"{FULLNAME}-data"
RESTORED_CLAIM = f"{FULLNAME}-data-restored"
TASK_TITLE = "HDB-304 ensayo: tarea de referencia"
TASK2_TITLE = "HDB-304 ensayo: escritura tras recuperar"
CRITERION_TEXT = "La tarea de referencia se relee tras la recuperacion"
EVIDENCE_PRODUCER = "hdb304-exercise"
CLAIM_ACTOR = "hdb304-agent"
GCM_AAD = b"hdb304-backup-v1"
MIN_MEM_AVAILABLE_KB = 20 * 1024 * 1024
TOKEN_RE = re.compile(r"__[A-Z0-9_]+__")


def load_volume_job_module():
    spec = importlib.util.spec_from_file_location(
        "hdb304_volume_job", JOB_DIR / "volume_job.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


VOLUME_JOB = load_volume_job_module()


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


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


KIND_CONFIG = """kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
name: hdb304
networking:
  disableDefaultCNI: false
containerdConfigPatches:
- |-
  [plugins."io.containerd.grpc.v1.cri".registry.mirrors."registry:5000"]
    endpoint = ["http://registry:5000"]
"""


class Runner:
    def __init__(self, args):
        self.args = args
        self.evidence = Path(args.evidence_dir)
        self.evidence.mkdir(parents=True, exist_ok=True)
        self.work = Path(tempfile.mkdtemp(prefix="hdb304-"))
        self.checks = []
        self.commands = []
        self.host = {}
        self.phases = {}
        self.kubeconfig = self.work / "kubeconfig"
        self.registry_port = free_port()
        self.tunnel_port = free_port()
        while self.tunnel_port == self.registry_port:
            self.tunnel_port = free_port()
        self.tunnel_proc = None
        self.tunnel_log = None
        self.cluster_created = False
        self.registry_started = False
        self.source_sha = None
        self.binary_sha = None
        self.local_tag = ""
        self.image_digest = None
        self.maint_digest = None
        self.chart_version = None
        self.chart_digest = None
        self.chart_package = None
        self.chart_pulled = None
        self.rendered_path = None
        self.push_refs = []
        self.gate_negatives = []
        self.gate_positive_entry = None
        self.flux_info = {}
        self.task_id = None
        self.task2_id = None
        self.claim_response = None
        self.pvc_uid_orig = None
        self.pvc_volume_orig = None
        self.tar_sha = None
        self.tar_bytes = None
        self.enc_bytes = None
        self.enc_sha = None
        self.key = None
        self.key_fingerprint = None
        self.dump_pre = None
        self.task1_rel = None
        self.task1_staged_sha = None
        self.evidence_rel = None
        self.evidence_staged_sha = None

    def env(self, extra=None):
        env = dict(os.environ)
        env["KUBECONFIG"] = str(self.kubeconfig)
        env["KIND_EXPERIMENTAL_PROVIDER"] = "podman"
        if extra:
            env.update(extra)
        return env

    def run(self, argv, timeout=300, env_extra=None, input_text=None,
            record=True):
        argv = [str(a) for a in argv]
        if record:
            self.commands.append(" ".join(argv))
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

    def run_bytes(self, argv, input_bytes=None, timeout=600):
        argv = [str(a) for a in argv]
        self.commands.append(" ".join(argv))
        try:
            proc = subprocess.run(
                argv, cwd=str(REPO), env=self.env(), input=input_bytes,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                timeout=timeout, check=False)
            return proc.returncode, proc.stdout, proc.stderr
        except subprocess.TimeoutExpired as exc:
            return 124, b"", b"<TIMEOUT>"
        except OSError as exc:
            return 127, b"", str(exc).encode()

    def kubectl(self, *args, timeout=300, record=True):
        return self.run(["kubectl", "--context", CONTEXT, *args],
                        timeout=timeout, record=record)

    def helm(self, *args, timeout=600):
        return self.run(["helm", *args], timeout=timeout)

    def check(self, check_id, ac, ok, detail):
        self.checks.append({
            "id": check_id, "ac": ac,
            "status": "PASS" if ok else "FAIL", "detail": detail,
        })
        print(f"{'PASS' if ok else 'FAIL'} [{ac}] {check_id}: {detail}",
              flush=True)
        return ok

    # -- host ------------------------------------------------------------

    def host_probe(self):
        mem_kb = None
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemAvailable:"):
                mem_kb = int(line.split()[1])
        _rc, kind_out, _e = self.run(["kind", "version"], timeout=60)
        _rc, kubectl_out, _e = self.run(
            ["kubectl", "version", "--client", "-o", "json"], timeout=60)
        _rc, helm_out, _e = self.run(["helm", "version", "--short"],
                                     timeout=60)
        _rc, podman_out, _e = self.run(["podman", "--version"], timeout=60)
        _rc, sha_out, _e = self.run(["git", "rev-parse", "HEAD"], timeout=60)
        self.source_sha = sha_out.strip() or None
        git_tree_dirty = bool(self.run(
            ["git", "status", "--porcelain"], timeout=60)[1].strip())
        self.binary_sha = sha256_file(self.args.binary)
        self.host = {
            "memAvailableKb": mem_kb,
            "kind": kind_out.strip().splitlines()[0] if kind_out.strip() else "",
            "kubectlClient": kubectl_out.strip()[:200],
            "helm": helm_out.strip(),
            "podman": podman_out.strip(),
            "sourceSha": self.source_sha,
            "gitTreeDirtyAtStart": git_tree_dirty,
            "binarySha256": self.binary_sha,
            "buildReceiptSha256": sha256_file(self.args.build_receipt),
        }
        chart = self.chart_validation()
        ok = (mem_kb is not None and mem_kb >= MIN_MEM_AVAILABLE_KB
              and chart["rc"] == 0 and chart["failed"] == 0)
        return self.check(
            "host_probe", "AC1", ok,
            f"MemAvailable={mem_kb} kB (threshold {MIN_MEM_AVAILABLE_KB}); "
            f"kind={self.host['kind']}; helm={self.host['helm']}; "
            f"podman={self.host['podman']}; validate_chart "
            f"rc={chart['rc']} passed={chart['passed']} "
            f"failed={chart['failed']}")

    def chart_validation(self):
        rc, out, err = self.run(
            ["python3", "deploy/helm/validate_chart.py"], timeout=900)
        combined = (out or "") + "\n" + (err or "")
        match = re.search(r"RESULT(?: BLOCKED)? passed=(\d+) failed=(\d+)",
                          combined)
        result = {
            "command": "python3 deploy/helm/validate_chart.py",
            "rc": rc,
            "passed": int(match.group(1)) if match else None,
            "failed": int(match.group(2)) if match else None,
            "blocked": "RESULT BLOCKED" in combined,
            "outputTail": tail(combined, 400),
        }
        self.host["chartValidation"] = result
        return result

    def gate_unit_tests(self):
        rc, out, err = self.run(
            ["python3", "deploy/promotion/test_check_promotion.py"],
            timeout=300)
        combined = (out or "") + "\n" + (err or "")
        match = re.search(r"RESULT passed=(\d+) failed=(\d+)", combined)
        self.host["gateUnitTests"] = {
            "command": "python3 deploy/promotion/test_check_promotion.py",
            "rc": rc,
            "passed": int(match.group(1)) if match else None,
            "failed": int(match.group(2)) if match else None,
            "outputTail": tail(combined, 400),
        }
        ok = rc == 0 and match and int(match.group(2)) == 0
        return self.check(
            "promotion_gate_unit_tests", "AC2", bool(ok),
            f"rc={rc} passed={self.host['gateUnitTests']['passed']} "
            f"failed={self.host['gateUnitTests']['failed']}; every deny "
            "code has an offline synthetic case")

    # -- image build -----------------------------------------------------

    def build_image(self):
        stage = Path(tempfile.mkdtemp(prefix="hdb304-stage-"))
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
            rev12 = (self.source_sha or "unknown")[:12]
            self.local_tag = f"localhost/hodei-boards:{APP_IMAGE_TAG}-{rev12}"
            rc, _out, err = self.run([
                "podman", "build", "-f", str(REPO / "deploy/oci/Dockerfile"),
                "--build-arg", "HODEI_BOARDS_VERSION=0.1.0",
                "--build-arg", f"SOURCE_REVISION={rev12}",
                "--pull=never", "-t", self.local_tag, str(stage),
            ], timeout=900)
            return self.check(
                "app_image_built", "AC1", rc == 0,
                f"podman build rc={rc} tag={self.local_tag} "
                f"binarySha256={self.binary_sha} err={tail(err)}")
        finally:
            shutil.rmtree(stage, ignore_errors=True)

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
        ], timeout=900)
        self.cluster_created = rc == 0
        node_detail = ""
        if rc == 0:
            _r, nout, _e = self.kubectl(
                "get", "node", NODE_CONTAINER,
                "-o", "jsonpath={.status.nodeInfo.containerRuntimeVersion}"
                " unit={.status.nodeInfo.kubeletVersion}", timeout=120)
            cni_rc, cni_out, _e = self.kubectl(
                "get", "ds", "kindnet", "-n", "kube-system",
                "-o", "jsonpath={.spec.template.spec.containers[0].image}",
                timeout=120)
            sc_rc, sc_out, _e = self.kubectl(
                "get", "sc", "standard", "-o", "jsonpath={.provisioner}",
                timeout=120)
            node_detail = (
                f"node={tail(nout)}; kindnetd={cni_out.strip() if cni_rc == 0 else '?'}; "
                f"storageclass-provisioner={sc_out.strip() if sc_rc == 0 else '?'}; "
                f"create-out={tail(out)}")
            self.host["cluster"] = {
                "node": nout.strip(),
                "kindnetdImage": cni_out.strip(),
                "storageClassProvisioner": sc_out.strip(),
            }
        return self.check(
            "kind_create", "AC1", rc == 0,
            f"rc={rc} cluster={CLUSTER} provider=podman cni=kindnetd(default) "
            f"{node_detail} err={tail(err)}")

    def start_registry(self):
        network = "kind"
        rc2, out2, _e = self.run([
            "podman", "inspect", NODE_CONTAINER,
            "--format", "{{json .NetworkSettings.Networks}}"], timeout=120)
        if rc2 == 0:
            try:
                nets = json.loads(out2)
                if "kind" in nets:
                    network = "kind"
                elif nets:
                    network = sorted(nets)[0]
            except json.JSONDecodeError:
                pass
        self.run(["podman", "rm", "-f", REGISTRY_CONTAINER], timeout=120)
        rc, _out, err = self.run([
            "podman", "run", "-d", "--name", REGISTRY_CONTAINER,
            "--network", network, "--network-alias", REGISTRY_ALIAS,
            "-p", f"127.0.0.1:{self.registry_port}:5000",
            REGISTRY_IMAGE], timeout=300)
        self.registry_started = rc == 0
        healthy = False
        if rc == 0:
            deadline = time.time() + 120
            while time.time() < deadline and not healthy:
                try:
                    conn = http.client.HTTPConnection(
                        "127.0.0.1", self.registry_port, timeout=3)
                    conn.request("GET", "/v2/")
                    resp = conn.getresponse()
                    resp.read()
                    conn.close()
                    healthy = resp.status == 200
                except (OSError, http.client.HTTPException):
                    pass
                if not healthy:
                    time.sleep(1)
        return self.check(
            "registry_start", "AC1", rc == 0 and healthy,
            f"rc={rc} container={REGISTRY_CONTAINER} network={network} "
            f"alias={REGISTRY_ALIAS} host_port=127.0.0.1:{self.registry_port} "
            f"healthy={healthy} err={tail(err)}")

    # -- registry pushes and OCI chart ------------------------------------

    def _registries_conf_env(self):
        conf = self.work / "registries.conf"
        conf.write_text(
            "[[registry]]\n"
            f'location = "127.0.0.1:{self.registry_port}"\n'
            "insecure = true\n"
            "[[registry]]\n"
            'location = "registry:5000"\n'
            "insecure = true\n"
        )
        return {"CONTAINERS_REGISTRIES_CONF": str(conf)}

    def _registry_digest(self, repo, tag, accept):
        try:
            conn = http.client.HTTPConnection(
                "127.0.0.1", self.registry_port, timeout=30)
            conn.request("GET", f"/v2/{repo}/manifests/{tag}",
                         headers={"Accept": accept})
            resp = conn.getresponse()
            resp.read()
            digest = resp.getheader("Docker-Content-Digest")
            conn.close()
            return digest
        except (OSError, http.client.HTTPException):
            return None

    def _push(self, local_ref, repo, tag):
        env_extra = self._registries_conf_env()
        push_ref = f"127.0.0.1:{self.registry_port}/{repo}:{tag}"
        sibling_ref = f"{REGISTRY_ALIAS}:5000/{repo}:{tag}"
        self.push_refs += [push_ref, sibling_ref]
        self.run(["podman", "tag", local_ref, push_ref], timeout=120)
        rc, _out, err = self.run(
            ["podman", "push", "--tls-verify=false", push_ref],
            timeout=900, env_extra=env_extra)
        digest = self._registry_digest(
            repo, tag,
            "application/vnd.oci.image.manifest.v1+json,"
            "application/vnd.docker.distribution.manifest.v2+json") \
            if rc == 0 else None
        return rc, push_ref, sibling_ref, digest, tail(err)

    def push_images(self):
        rc, push_ref, _sib, digest, err = self._push(
            self.local_tag, REGISTRY_REPO, APP_IMAGE_TAG)
        self.image_digest = digest
        rc_exists, _o, _e = self.run(
            ["podman", "image", "exists", MAINT_BASE_IMAGE], timeout=120)
        maint_detail = ""
        ok = rc == 0 and bool(digest)
        if rc_exists != 0:
            rc_pull, _o2, err2 = self.run(
                ["podman", "pull", MAINT_BASE_IMAGE], timeout=900)
            maint_detail = f"pull rc={rc_pull} err={tail(err2)}; "
            ok = ok and rc_pull == 0
        if ok:
            rc_m, _pr, _sr, digest_m, err_m = self._push(
                MAINT_BASE_IMAGE, MAINT_REPO, APP_IMAGE_TAG)
            self.maint_digest = digest_m
            probe_rc, probe_out, probe_err = (self.run([
                "podman", "run", "--rm", MAINT_BASE_IMAGE, "python3", "-c",
                "import sqlite3; print(sqlite3.sqlite_version)",
            ], timeout=180) if rc_m == 0 else (1, "", "push failed"))
            sqlite_ok = probe_rc == 0 and bool(probe_out.strip())
            maint_detail += (
                f"maint rc={rc_m} digest={digest_m} "
                f"sqlite3-in-image={sqlite_ok} ({tail(probe_out + probe_err)}) "
                f"err={err_m}")
            ok = ok and rc_m == 0 and bool(digest_m) and sqlite_ok
        return self.check(
            "images_pushed_by_digest", "AC1", ok,
            f"app rc={rc} pushRef={push_ref} digest={digest} err={err}; "
            f"{maint_detail}")

    def node_image_ref(self):
        return (f"{REGISTRY_ALIAS}:5000/{REGISTRY_REPO}@{self.image_digest}"
                if self.image_digest else "")

    def node_repo(self):
        return f"{REGISTRY_ALIAS}:5000/{REGISTRY_REPO}"

    def maint_image_ref(self):
        return f"{REGISTRY_ALIAS}:5000/{MAINT_REPO}@{self.maint_digest}"

    def chart_oci(self):
        chart_yaml = (REPO / "deploy/helm/hodei-boards/Chart.yaml") \
            .read_text(encoding="utf-8")
        match = re.search(r"^version:\s*(\S+)", chart_yaml, re.M)
        self.chart_version = match.group(1) if match else None
        dest = self.work / "charts"
        dest.mkdir(parents=True, exist_ok=True)
        rc_pkg, out_pkg, err_pkg = self.helm(
            "package", str(REPO / "deploy/helm/hodei-boards"),
            "--destination", str(dest), timeout=300)
        self.chart_package = dest / f"hodei-boards-{self.chart_version}.tgz"
        oci_ref = f"oci://127.0.0.1:{self.registry_port}/charts"
        rc_push, out_push, err_push = self.helm(
            "push", "--plain-http", str(self.chart_package), oci_ref,
            timeout=600)
        push_digest = None
        dm = re.search(r"Digest:\s*(sha256:[a-f0-9]{64})",
                       (out_push or "") + (err_push or ""))
        if dm:
            push_digest = dm.group(1)
        header_digest = self._registry_digest(
            CHART_REPO, self.chart_version,
            "application/vnd.oci.image.manifest.v1+json") \
            if rc_push == 0 else None
        self.chart_digest = header_digest or push_digest
        pulled_dir = self.work / "pulled"
        pulled_dir.mkdir(parents=True, exist_ok=True)
        rc_pull, out_pull, err_pull = self.helm(
            "pull", "--plain-http", f"{oci_ref}/hodei-boards",
            "--version", str(self.chart_version),
            "--destination", str(pulled_dir), timeout=600)
        self.chart_pulled = pulled_dir / \
            f"hodei-boards-{self.chart_version}.tgz"
        pull_digest = None
        dm = re.search(r"Digest:\s*(sha256:[a-f0-9]{64})",
                       (out_pull or "") + (err_pull or ""))
        if dm:
            pull_digest = dm.group(1)
        rendered_ok, rendered_detail = self.render_from_pulled()
        ok = (rc_pkg == 0 and rc_push == 0 and rc_pull == 0
              and self.chart_package.is_file() and self.chart_pulled.is_file()
              and bool(self.chart_digest)
              and self.chart_digest in (push_digest, pull_digest)
              and header_digest == push_digest == pull_digest
              and rendered_ok)
        self.phases["chart_oci"] = {
            "version": self.chart_version, "digest": self.chart_digest,
            "pushDigest": push_digest, "headerDigest": header_digest,
            "pullDigest": pull_digest, "ociRef": oci_ref,
            "packageRc": rc_pkg, "pushRc": rc_push, "pullRc": rc_pull,
        }
        return self.check(
            "chart_oci_pushed_pulled_rendered", "AC1", ok,
            f"version={self.chart_version} package rc={rc_pkg} "
            f"({tail(out_pkg + err_pkg)}); push rc={rc_push} "
            f"digest={push_digest}; registry header={header_digest}; "
            f"pull rc={rc_pull} digest={pull_digest}; {rendered_detail}")

    def render_from_pulled(self):
        if not self.chart_pulled or not self.chart_pulled.is_file():
            return False, "pulled chart missing"
        rc, out, err = self.helm(
            "template", RELEASE, str(self.chart_pulled),
            "--namespace", APP_NS,
            "--set", f"image.repository={self.node_repo()}",
            "--set-string", f"image.digest={self.image_digest}",
            "--set", "bootstrap=true", timeout=300)
        if rc != 0:
            return False, f"helm template from pulled chart rc={rc} err={tail(err)}"
        self.rendered_path = self.work / "rendered.yaml"
        self.rendered_path.write_text(out, encoding="utf-8")
        found = self.node_image_ref() in out
        return found, (f"helm template (pulled OCI chart) rc={rc} "
                       f"image-present={found} bytes={len(out)}")

    # -- application under the chart -------------------------------------

    def apply_manifest(self, obj, namespace=None):
        argv = ["kubectl", "--context", CONTEXT, "apply", "-f", "-"]
        if namespace:
            argv += ["-n", namespace]
        return self.run(argv, timeout=120,
                        input_text=json.dumps(obj) + "\n")

    def apply_text(self, text, namespace=None):
        argv = ["kubectl", "--context", CONTEXT, "apply", "-f", "-"]
        if namespace:
            argv += ["-n", namespace]
        return self.run(argv, timeout=120, input_text=text)

    def app_pod_name(self, record=False):
        rc, out, _e = self.kubectl(
            "get", "pods", "-n", APP_NS, "-l",
            "app.kubernetes.io/name=hodei-boards,"
            "app.kubernetes.io/instance=boards",
            "-o", "jsonpath={.items[0].metadata.name}",
            timeout=120, record=record)
        return out.strip() if rc == 0 else ""

    def deployment_claim(self):
        rc, out, _e = self.kubectl(
            "get", "deployment", FULLNAME, "-n", APP_NS, "-o", "json",
            timeout=120, record=False)
        if rc != 0:
            return None, None
        dep = json.loads(out)
        claim = None
        for vol in dep["spec"]["template"]["spec"].get("volumes", []):
            if vol.get("name") == "data":
                claim = (vol.get("persistentVolumeClaim") or {}).get("claimName")
        return claim, dep["spec"].get("replicas")

    def deployment_image(self):
        rc, out, _e = self.kubectl(
            "get", "deployment", FULLNAME, "-n", APP_NS,
            "-o", "jsonpath={.spec.template.spec.containers[0].image}",
            timeout=120, record=False)
        return out.strip() if rc == 0 else ""

    def pvc_info(self, claim):
        rc, out, _e = self.kubectl(
            "get", "pvc", claim, "-n", APP_NS, "-o", "json",
            timeout=120, record=False)
        if rc != 0:
            return None
        pvc = json.loads(out)
        return {
            "uid": (pvc.get("metadata") or {}).get("uid"),
            "phase": (pvc.get("status") or {}).get("phase"),
            "volume": (pvc.get("spec") or {}).get("volumeName"),
            "storageClass": (pvc.get("spec") or {}).get("storageClassName"),
            "accessModes": (pvc.get("spec") or {}).get("accessModes"),
            "annotations": (pvc.get("metadata") or {}).get("annotations") or {},
        }

    def rollout_ready(self, timeout_s=600):
        rc, out, err = self.kubectl(
            "rollout", "status", f"deployment/{FULLNAME}", "-n", APP_NS,
            f"--timeout={timeout_s}s", timeout=timeout_s + 100)
        return rc == 0, f"rc={rc} out={tail(out)} err={tail(err)}"

    def http_tunnel(self, method, path, body=None, timeout=30):
        conn = http.client.HTTPConnection(
            "localhost", self.tunnel_port, timeout=timeout)
        payload = json.dumps(body) if body is not None else None
        headers = {"Content-Type": "application/json"} if payload else {}
        conn.request(method, path, body=payload, headers=headers)
        resp = conn.getresponse()
        data = resp.read().decode(errors="replace")
        conn.close()
        return resp.status, data

    def tunnel_diag(self):
        diag = getattr(self, "tunnel_diag_text", "")
        try:
            log = (self.work / "port-forward.log").read_text(errors="replace")
            diag += f" port-forward-log={tail(log, 300)}"
        except OSError:
            pass
        return diag

    def tunnel_up(self, timeout_s=180):
        self.tunnel_down()
        self.tunnel_port = free_port()
        self.tunnel_diag_text = f"port=localhost:{self.tunnel_port}"
        self.tunnel_log = open(self.work / "port-forward.log", "ab")
        self.tunnel_proc = subprocess.Popen(
            ["kubectl", "--context", CONTEXT, "port-forward",
             "-n", APP_NS, f"svc/{FULLNAME}", f"{self.tunnel_port}:6420"],
            cwd=str(REPO), env=self.env(),
            stdout=self.tunnel_log, stderr=subprocess.STDOUT)
        self.commands.append(
            f"kubectl --context {CONTEXT} port-forward -n {APP_NS} "
            f"svc/{FULLNAME} {self.tunnel_port}:6420 (detached; /readyz gated)")
        deadline = time.time() + timeout_s
        while time.time() < deadline:
            try:
                status, body = self.http_tunnel("GET", "/readyz", timeout=5)
                self.tunnel_diag_text += \
                    f" last=/readyz {status} {tail(body, 120)}"
                if status == 200:
                    return True
            except (OSError, http.client.HTTPException) as exc:
                self.tunnel_diag_text += f" last-error={exc!r}"
            if self.tunnel_proc.poll() is not None:
                self.tunnel_diag_text += \
                    f" port-forward exited rc={self.tunnel_proc.poll()}"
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

    def oci_chart_ref(self):
        return f"oci://127.0.0.1:{self.registry_port}/charts/hodei-boards"

    def chart_argv(self, verb, bootstrap, existing_claim=None, wait=False):
        argv = [verb, RELEASE, self.oci_chart_ref(),
                "--plain-http", "--version", str(self.chart_version),
                "-n", APP_NS,
                "--set", f"image.repository={self.node_repo()}",
                "--set-string", f"image.digest={self.image_digest}",
                "--set", f"bootstrap={str(bootstrap).lower()}"]
        if existing_claim:
            argv += ["--set", f"persistence.existingClaim={existing_claim}"]
        if wait:
            argv += ["--wait", "--timeout=300s"]
        return argv

    def helm_history_text(self):
        _rc, out, _e = self.helm("history", RELEASE, "-n", APP_NS,
                                 timeout=120)
        return " | ".join(out.strip().splitlines())

    def install_from_oci(self):
        self.kubectl("create", "ns", APP_NS, timeout=120)
        self.kubectl(
            "label", "ns", APP_NS,
            "pod-security.kubernetes.io/enforce=restricted",
            "pod-security.kubernetes.io/audit=restricted",
            "pod-security.kubernetes.io/warn=restricted", timeout=120)
        rc, out, err = self.helm(
            *self.chart_argv("install", True, wait=True), timeout=900)
        if rc != 0:
            return self.check(
                "install_from_oci_new_namespace", "AC1", False,
                f"helm install (OCI chart {self.oci_chart_ref()} "
                f"--version {self.chart_version}) rc={rc} "
                f"out={tail(out)} err={tail(err)}")
        ready, rdetail = self.rollout_ready()
        info = self.pvc_info(ORIG_CLAIM) or {}
        self.pvc_uid_orig = info.get("uid")
        self.pvc_volume_orig = info.get("volume")
        keep = (info.get("annotations") or {}).get("helm.sh/resource-policy")
        image = self.deployment_image()
        claim, _rep = self.deployment_claim()
        self.phases["install"] = {
            "deploymentImage": image, "claim": claim, "pvc": info,
            "helmHistory": self.helm_history_text(),
            "namespace": APP_NS, "ociChart": self.oci_chart_ref(),
        }
        ok = (ready and keep == "keep" and bool(self.pvc_uid_orig)
              and image == self.node_image_ref() and claim == ORIG_CLAIM)
        return self.check(
            "install_from_oci_new_namespace", "AC1", ok,
            f"fresh namespace {APP_NS}; helm install from OCI chart "
            f"rc={rc}; rollout {rdetail}; image={image} "
            f"expected={self.node_image_ref()}; pvc={ORIG_CLAIM} "
            f"uid={self.pvc_uid_orig} volume={self.pvc_volume_orig} "
            f"phase={info.get('phase')} modes={info.get('accessModes')} "
            f"sc={info.get('storageClass')} keep={keep!r}")

    def seed_task(self):
        if not self.tunnel_up():
            return self.check("seed_task_and_evidence", "AC1", False,
                              "port-forward did not reach /readyz; "
                              + self.tunnel_diag())
        confirmed = []
        details = []
        ok = True
        try:
            status, body = self.http_tunnel("GET", "/healthz")
            ok = ok and status == 200
            details.append(f"GET /healthz={status}")
            status, body = self.http_tunnel("GET", "/api/capabilities")
            ok = ok and status == 200
            details.append(f"GET /api/capabilities={status}")
            status, body = self.http_tunnel("POST", "/api/tasks", {
                "title": TASK_TITLE,
                "description": "Creada en el namespace nuevo del ensayo HDB-304",
                "acceptanceCriteriaItems": [
                    {"text": CRITERION_TEXT, "checked": False}],
            })
            created = status in (200, 201)
            self.task_id = find_task_id(json.loads(body)) if created else None
            ok = ok and created and bool(self.task_id)
            confirmed.append({"op": "create_task_1", "id": self.task_id,
                              "at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                              "status": status})
            details.append(f"POST /api/tasks={status} id={self.task_id}")
            status, body = self.http_tunnel(
                "POST", f"/api/tasks/{self.task_id}/evidence", {
                    "criterionIndex": 1, "result": "pass",
                    "producer": EVIDENCE_PRODUCER,
                    "method": "ensayo kind HDB-304 promocion privada",
                    "note": "Evidencia registrada antes de la recuperacion",
                    "codeRevision": (self.source_sha or "")[:12],
                })
            ok = ok and status == 200
            confirmed.append({"op": "evidence_add", "id": self.task_id,
                              "at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                              "status": status})
            details.append(f"POST evidence={status}")
            status, body = self.http_tunnel(
                "POST", f"/api/tasks/{self.task_id}/claim",
                {"actor": CLAIM_ACTOR, "leaseTtlSeconds": 3600})
            claim_ok = status == 200
            self.claim_response = json.loads(body) if claim_ok else None
            ok = ok and claim_ok
            confirmed.append({"op": "claim", "id": self.task_id,
                              "at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                              "status": status})
            details.append(f"POST claim={status}")
        except (OSError, http.client.HTTPException,
                json.JSONDecodeError) as exc:
            ok = False
            details.append(f"exception={exc!r}")
        finally:
            self.tunnel_down()
        self.host["confirmedWrites"] = confirmed
        if ok and self.task_id:
            pod = self.app_pod_name()
            demo_cmd = (
                "cd /var/lib/hodei-boards && hodei-boards task execution demo "
                f"{self.task_id} --criterion 1 --actor hdb304-exercise"
            )
            rc_demo, out_demo, err_demo = self.kubectl(
                "exec", f"pod/{pod}", "-n", APP_NS, "--",
                "sh", "-c", demo_cmd, timeout=300)
            demo_ok = rc_demo == 0 and '"ok": true' in out_demo
            ok = ok and demo_ok
            confirmed.append({
                "op": "execution_demo_journal_seed", "id": self.task_id,
                "at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                "status": 0})
            self.host["confirmedWrites"] = confirmed
            details.append(
                f"exec demo rc={rc_demo} ok-json={demo_ok} "
                f"out={tail(out_demo, 200)} err={tail(err_demo, 200)}")
        return self.check("seed_task_and_evidence", "AC1", ok,
                          "; ".join(details))

    # -- promotion gate against the live cluster -------------------------

    def gather(self, label):
        snapshot = self.work / f"snapshot-{label}.json"
        evidence = self.work / f"csi-evidence-{label}.json"
        rc, out, err = self.run([
            sys.executable, str(PROMOTION_DIR / "gather_snapshot.py"),
            "--context", CONTEXT,
            "--namespace", APP_NS, "--claim", ORIG_CLAIM,
            "--out", str(snapshot), "--csi-evidence-out", str(evidence),
        ], timeout=600)
        summary = {}
        try:
            summary = json.loads(out.strip().splitlines()[-1]) if out.strip() else {}
        except (json.JSONDecodeError, IndexError):
            summary = {}
        return rc == 0, snapshot, evidence, \
            f"rc={rc} summary={summary} err={tail(err)}"

    def run_gate(self, label, snapshot, evidence_path=None,
                 expected_digest=None, strict=False, recorded=True):
        verdict_path = self.work / f"gate-{label}.json"
        argv = [sys.executable, str(PROMOTION_DIR / "check_promotion.py"),
                "check",
                "--rendered", str(self.rendered_path),
                "--cluster", str(snapshot),
                "--namespace", APP_NS,
                "--expected-image-repository", self.node_repo(),
                "--expected-image-digest",
                expected_digest or self.image_digest,
                "--expected-chart-digest", str(self.chart_digest),
                "--observed-chart-digest", str(self.chart_digest),
                "--output", str(verdict_path)]
        if evidence_path:
            argv += ["--csi-evidence", str(evidence_path)]
        if strict:
            argv += ["--strict"]
        rc, out, err = self.run(argv, timeout=300)
        verdict = {}
        if verdict_path.is_file():
            try:
                verdict = json.loads(verdict_path.read_text())
            except json.JSONDecodeError:
                verdict = {}
        if not verdict and out.strip():
            try:
                verdict = json.loads(out)
            except json.JSONDecodeError:
                verdict = {}
        entry = {
            "case": label, "rc": rc,
            "verdict": verdict.get("verdict"),
            "failedCodes": verdict.get("failedCodes") or [],
            "notRunCodes": verdict.get("notRunCodes") or [],
            "checks": verdict.get("checks") or [],
            "stderrTail": tail(err),
        }
        if recorded:
            self.gate_negatives.append(entry)
        return entry

    def gate_positive(self):
        ok_gather, snapshot, evidence, gdetail = self.gather("positive")
        if not ok_gather:
            return self.check("promotion_gate_positive_live", "AC2", False,
                              f"gather failed: {gdetail}")
        entry = self.run_gate("positive", snapshot, evidence, recorded=False)
        self.gate_positive_entry = entry
        codes_failed = entry["failedCodes"]
        ok = (entry["rc"] == 0 and entry["verdict"] == "PROMOTE"
              and not codes_failed
              and "csi-driver-not-run" in entry["notRunCodes"]
              and "networkpolicy-enforcement-not-evidenced"
              in entry["notRunCodes"])
        ev = json.loads(evidence.read_text()) if evidence.is_file() else {}
        self.phases["gate_positive"] = {
            "verdict": entry["verdict"], "failedCodes": codes_failed,
            "notRunCodes": entry["notRunCodes"],
            "csiEvidence": {k: ev.get(k) for k in
                            ("storageClass", "provisioner",
                             "provisionerKind", "claim")},
            "gather": gdetail,
        }
        return self.check(
            "promotion_gate_positive_live", "AC2", ok,
            f"{gdetail}; gate rc={entry['rc']} verdict={entry['verdict']} "
            f"failed={codes_failed} notRun={entry['notRunCodes']} "
            "(NOT_RUN enforcement/CSI-driver declared, not hidden)")

    def gate_negative_digest(self):
        _ok, snapshot, evidence, _d = self.gather("neg-digest")
        wrong = "sha256:" + "9" * 64
        entry = self.run_gate("neg-digest", snapshot, evidence,
                              expected_digest=wrong)
        ok = entry["rc"] == 1 and "digest-mismatch" in entry["failedCodes"]
        return self.check(
            "promotion_gate_denies_digest", "AC2", ok,
            f"expected wrong digest {wrong[:19]}...; gate rc={entry['rc']} "
            f"verdict={entry['verdict']} failed={entry['failedCodes']}")

    def gate_negative_broad_credentials(self):
        binding = {
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "ClusterRoleBinding",
            "metadata": {"name": "hdb304-neg-admin"},
            "roleRef": {"kind": "ClusterRole", "name": "cluster-admin",
                        "apiGroup": "rbac.authorization.k8s.io"},
            "subjects": [{"kind": "ServiceAccount", "name": FULLNAME,
                          "namespace": APP_NS}],
        }
        rc_apply, _o, err_apply = self.apply_manifest(binding)
        entry = None
        ok_gather, snapshot, evidence, _d = self.gather("neg-creds") \
            if rc_apply == 0 else (False, None, None, "apply failed")
        if ok_gather:
            entry = self.run_gate("neg-creds", snapshot, evidence)
        self.kubectl("delete", "clusterrolebinding", "hdb304-neg-admin",
                     "--ignore-not-found=true", timeout=120)
        ok = (rc_apply == 0 and entry is not None and entry["rc"] == 1
              and "broad-credentials-cluster-admin" in entry["failedCodes"])
        return self.check(
            "promotion_gate_denies_broad_credentials", "AC2", ok,
            f"created real ClusterRoleBinding hdb304-neg-admin -> "
            f"cluster-admin for SA {FULLNAME} (apply rc={rc_apply} "
            f"{tail(err_apply)}), gathered snapshot, gate rc="
            f"{entry['rc'] if entry else '?'} verdict="
            f"{entry['verdict'] if entry else '?'} failed="
            f"{entry['failedCodes'] if entry else '?'}; binding deleted")

    def good_networkpolicy_text(self):
        rc, out, err = self.helm(
            "template", RELEASE, str(self.chart_pulled),
            "--namespace", APP_NS,
            "--set", f"image.repository={self.node_repo()}",
            "--set-string", f"image.digest={self.image_digest}",
            "--set", "bootstrap=true",
            "--show-only", "templates/networkpolicy.yaml", timeout=300)
        return rc, out, f"rc={rc} err={tail(err)}"

    def gate_negative_networkpolicy_missing(self):
        rc_del, _o, _e = self.kubectl(
            "delete", "networkpolicy", FULLNAME, "-n", APP_NS,
            "--ignore-not-found=true", timeout=120)
        entry = None
        ok_gather, snapshot, evidence, _d = self.gather("neg-np-missing")
        if ok_gather:
            entry = self.run_gate("neg-np-missing", snapshot, evidence)
        rc_tpl, np_text, tpl_detail = self.good_networkpolicy_text()
        rc_restore = -1
        if rc_tpl == 0:
            rc_restore, _o, _e = self.apply_text(np_text, namespace=APP_NS)
        ok = (entry is not None and entry["rc"] == 1
              and "networkpolicy-missing" in entry["failedCodes"]
              and rc_restore == 0)
        return self.check(
            "promotion_gate_denies_networkpolicy_missing", "AC2", ok,
            f"deleted live NetworkPolicy {FULLNAME} (rc={rc_del}); gate "
            f"rc={entry['rc'] if entry else '?'} failed="
            f"{entry['failedCodes'] if entry else '?'}; restored from "
            f"rendered chart NP ({tpl_detail}; apply rc={rc_restore})")

    def gate_negative_networkpolicy_selector(self):
        self.kubectl("delete", "networkpolicy", FULLNAME, "-n", APP_NS,
                     "--ignore-not-found=true", timeout=120)
        wrong = {
            "apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy",
            "metadata": {"name": FULLNAME},
            "spec": {"podSelector": {"matchLabels": {
                        "app.kubernetes.io/name": "otra-app"}},
                     "policyTypes": ["Ingress", "Egress"],
                     "ingress": [], "egress": []},
        }
        rc_apply, _o, err_apply = self.apply_manifest(wrong, namespace=APP_NS)
        entry = None
        ok_gather, snapshot, evidence, _d = self.gather("neg-np-selector")
        if ok_gather:
            entry = self.run_gate("neg-np-selector", snapshot, evidence)
        self.kubectl("delete", "networkpolicy", FULLNAME, "-n", APP_NS,
                     "--ignore-not-found=true", timeout=120)
        rc_tpl, np_text, _td = self.good_networkpolicy_text()
        rc_restore = -1
        if rc_tpl == 0:
            rc_restore, _o, _e = self.apply_text(np_text, namespace=APP_NS)
        ok = (rc_apply == 0 and entry is not None and entry["rc"] == 1
              and "networkpolicy-selector-mismatch" in entry["failedCodes"]
              and rc_restore == 0)
        return self.check(
            "promotion_gate_denies_networkpolicy_selector", "AC2", ok,
            f"replaced live NetworkPolicy with one selecting "
            f"app=otra-app (apply rc={rc_apply} {tail(err_apply)}); gate "
            f"failed={entry['failedCodes'] if entry else '?'}; good policy "
            f"restored (apply rc={rc_restore})")

    def gate_negative_csi(self):
        _ok, snapshot, evidence, _d = self.gather("neg-csi")
        missing = self.run_gate("neg-csi-missing", snapshot, None)
        bogus = self.work / "csi-evidence-bogus.json"
        ev = json.loads(evidence.read_text())
        ev["provisioner"] = "inventado.example.com"
        bogus.write_text(json.dumps(ev), encoding="utf-8")
        mismatch = self.run_gate("neg-csi-mismatch", snapshot, bogus)
        ok = (missing["rc"] == 1 and "csi-evidence-missing" in missing["failedCodes"]
              and mismatch["rc"] == 1
              and "csi-evidence-provisioner-mismatch" in mismatch["failedCodes"])
        return self.check(
            "promotion_gate_denies_without_csi_evidence", "AC2", ok,
            f"without evidence file: failed={missing['failedCodes']}; "
            f"provisioner tampered to inventado.example.com: "
            f"failed={mismatch['failedCodes']}")

    def gate_negative_strict(self):
        _ok, snapshot, evidence, _d = self.gather("neg-strict")
        entry = self.run_gate("neg-strict", snapshot, evidence, strict=True)
        ok = (entry["rc"] == 1 and entry["verdict"] == "DENY"
              and "csi-driver-not-run" in entry["notRunCodes"]
              and "networkpolicy-enforcement-not-evidenced"
              in entry["notRunCodes"])
        return self.check(
            "promotion_gate_denies_strict_mode", "AC2", ok,
            f"--strict gate rc={entry['rc']} verdict={entry['verdict']} "
            f"failed={entry['failedCodes']} notRun={entry['notRunCodes']} "
            "(kindnetd enforcement + CSI driver are NOT_RUN in kind, so "
            "strict promotion to a real cluster is denied)")

    def render_flux(self):
        out_path = self.evidence / "flux-pinned.yaml"
        rc, out, err = self.run([
            sys.executable, str(PROMOTION_DIR / "check_promotion.py"),
            "render-flux",
            "--template", str(PROMOTION_DIR / "flux" / "helmrelease.yaml"),
            "--output", str(out_path),
            "--namespace", APP_NS,
            "--chart-url", f"oci://127.0.0.1:{self.registry_port}/charts",
            "--chart-version", str(self.chart_version),
            "--chart-digest", str(self.chart_digest),
            "--image-repository", self.node_repo(),
            "--image-digest", str(self.image_digest),
            "--storage-class", "standard",
        ], timeout=120)
        text = out_path.read_text(encoding="utf-8") if out_path.is_file() else ""
        tokens_left = TOKEN_RE.findall(text)
        pinned = (self.chart_version in text
                  and str(self.chart_digest) in text
                  and str(self.image_digest) in text
                  and "registry:5000" in text)
        rc_dry, dry_out, dry_err = self.kubectl(
            "apply", "--dry-run=client", "--validate=false",
            "-f", str(out_path), timeout=120)
        self.flux_info = {
            "file": "flux-pinned.yaml", "renderRc": rc,
            "chartVersion": self.chart_version,
            "chartDigest": self.chart_digest,
            "imageDigest": self.image_digest,
            "imageRepository": self.node_repo(),
            "tokensLeft": tokens_left, "pinned": pinned,
            "kubectlDryRunClientRc": rc_dry,
            "kubectlDryRunDetail": tail(dry_out + dry_err, 300),
            "reconciliation": "NOT_RUN: no Flux controllers installed in the "
                              "kind cluster; only the pinned manifest was "
                              "rendered and client-dry-run parsed.",
            "renderSummary": tail(out, 300),
        }
        ok = rc == 0 and pinned and not tokens_left
        return self.check(
            "flux_example_pinned", "AC1", ok,
            f"render-flux rc={rc}; version={self.chart_version} "
            f"chartDigest={self.chart_digest} imageDigest="
            f"{self.image_digest} tokensLeft={tokens_left} pinned={pinned}; "
            f"kubectl dry-run=client --validate=false rc={rc_dry} "
            f"({tail(dry_out + dry_err, 200)}); {err}")

    # -- backup/restore (HDB-299 mechanism) -------------------------------

    def scale_to_zero(self, check_id):
        self.tunnel_down()
        rc, out, err = self.kubectl(
            "scale", f"deployment/{FULLNAME}", "-n", APP_NS,
            "--replicas=0", timeout=300)
        gone = False
        deadline = time.time() + 240
        while time.time() < deadline and not gone:
            pod = self.app_pod_name()
            _claim, replicas = self.deployment_claim()
            gone = (pod == "" and replicas == 0)
            if not gone:
                time.sleep(3)
        return self.check(
            check_id, "AC1", rc == 0 and gone,
            f"scale rc={rc} err={tail(err)}; app_pod={self.app_pod_name()!r}; "
            f"replicas={self.deployment_claim()[1]}")

    def ensure_scripts_configmap(self):
        self.kubectl("delete", "configmap", "hdb299-volume-job-scripts",
                     "-n", APP_NS, "--ignore-not-found=true", timeout=120)
        rc, _out, err = self.kubectl(
            "create", "configmap", "hdb299-volume-job-scripts", "-n", APP_NS,
            f"--from-file=volume_job.py={JOB_DIR / 'volume_job.py'}",
            timeout=120)
        return rc == 0, f"rc={rc} err={tail(err)}"

    def render_and_apply_job(self, name, claim, read_only, args_list,
                             expected_sha=""):
        template = (JOB_DIR / "volume-jobs.yaml").read_text(encoding="utf-8")
        rendered = (
            template.replace("__JOB_NAME__", name)
            .replace("__IMAGE__", self.maint_image_ref())
            .replace("__ARGS_JSON__", json.dumps(args_list))
            .replace("__CLAIM__", claim)
            .replace("__DATA_READ_ONLY__",
                     "true" if read_only else "false")
            .replace("__EXPECTED_SHA256__", expected_sha)
        )
        leftovers = TOKEN_RE.findall(rendered)
        if leftovers:
            return False, f"unrendered tokens: {leftovers}"
        rc, _out, err = self.apply_text(rendered, namespace=APP_NS)
        return rc == 0, f"rc={rc} err={tail(err)}"

    def job_pod(self, job_name, record=False):
        rc, out, _e = self.kubectl(
            "get", "pods", "-n", APP_NS, "-l", f"job-name={job_name}",
            "-o", "jsonpath={.items[0].metadata.name}",
            timeout=120, record=record)
        return out.strip() if rc == 0 else ""

    def job_pod_phase(self, pod, record=False):
        rc, out, _e = self.kubectl(
            "get", "pod", pod, "-n", APP_NS,
            "-o", "jsonpath={.status.phase}", timeout=120, record=record)
        return out.strip() if rc == 0 else ""

    def job_exit_code(self, pod, record=False):
        rc, out, _e = self.kubectl(
            "get", "pod", pod, "-n", APP_NS,
            "-o", "jsonpath={.status.containerStatuses[0].state.terminated.exitCode}",
            timeout=120, record=record)
        try:
            return int(out.strip())
        except (ValueError, AttributeError):
            return None

    def wait_job_pod_running(self, job_name, timeout_s=300):
        deadline = time.time() + timeout_s
        pod = ""
        while time.time() < deadline:
            pod = self.job_pod(job_name)
            if pod:
                phase = self.job_pod_phase(pod)
                if phase in ("Running", "Succeeded", "Failed"):
                    return pod, phase
            time.sleep(3)
        return pod, self.job_pod_phase(pod) if pod else "not-found"

    def wait_log_line(self, pod, prefix, timeout_s=300):
        deadline = time.time() + timeout_s
        last = ""
        while time.time() < deadline:
            rc, out, err = self.kubectl(
                "logs", f"pod/{pod}", "-n", APP_NS, timeout=120,
                record=False)
            last = out or ""
            for line in last.splitlines():
                if line.startswith(prefix):
                    return line.strip(), last
            if self.job_exit_code(pod) is not None:
                break
            time.sleep(3)
        return None, last

    def pod_diagnostics(self, pod):
        phase = self.job_pod_phase(pod)
        code = self.job_exit_code(pod)
        _r, dout, _e = self.kubectl(
            "describe", "pod", pod, "-n", APP_NS, timeout=120,
            record=False)
        return (f"phase={phase} exitCode={code} "
                f"describe-tail={tail(dout, 600)}")

    def exec_cat(self, pod, path):
        code = ("import sys;"
                f"sys.stdout.buffer.write(open({path!r},'rb').read())")
        return self.run_bytes(
            ["kubectl", "--context", CONTEXT, "exec", f"pod/{pod}",
             "-n", APP_NS, "--", "python3", "-c", code], timeout=300)

    def exec_touch(self, pod, path):
        code = f"import pathlib; pathlib.Path({path!r}).touch(exist_ok=True)"
        rc, _out, err = self.run(
            ["kubectl", "--context", CONTEXT, "exec", f"pod/{pod}",
             "-n", APP_NS, "--", "python3", "-c", code], timeout=120)
        return rc == 0, tail(err)

    def exec_stream_tar(self, pod, tar_bytes):
        code = (
            "import pathlib, sys;"
            "pathlib.Path('/scratch').mkdir(parents=True, exist_ok=True);"
            "open('/scratch/incoming.tar.gz','wb').write(sys.stdin.buffer.read())"
        )
        rc, _out, err = self.run_bytes(
            ["kubectl", "--context", CONTEXT, "exec", "-i", f"pod/{pod}",
             "-n", APP_NS, "--", "python3", "-c", code],
            input_bytes=tar_bytes, timeout=300)
        return rc, tail(err.decode(errors="replace")
                        if isinstance(err, bytes) else err)

    def wait_job_done(self, job_name, pod, timeout_s=300):
        deadline = time.time() + timeout_s
        while time.time() < deadline:
            code = self.job_exit_code(pod)
            if code is not None:
                return code
            time.sleep(3)
        return None

    def delete_job(self, job_name):
        self.kubectl("delete", "job", job_name, "-n", APP_NS,
                     "--wait=true", "--ignore-not-found=true", timeout=300)

    def run_inspect(self, claim, job_name):
        ok_apply, detail = self.render_and_apply_job(
            job_name, claim, True,
            ["--mode", "inspect", "--src", "/data", "--scratch", "/scratch"])
        if not ok_apply:
            return None, f"apply failed: {detail}"
        pod, phase = self.wait_job_pod_running(job_name)
        if not pod or phase not in ("Running", "Succeeded", "Failed"):
            self.delete_job(job_name)
            return None, f"pod={pod} phase={phase}"
        line, logs = self.wait_log_line(pod, "INSPECT_READY")
        if line is None:
            diag = self.pod_diagnostics(pod)
            self.delete_job(job_name)
            return None, (f"no INSPECT_READY (pod={pod} phase={phase}); "
                          f"logs={tail(logs, 400)}; {diag}")
        rc, out, err = self.exec_cat(pod, "/scratch/inspect.json")
        touch_ok, touch_err = self.exec_touch(pod, "/scratch/.release")
        code = self.wait_job_done(job_name, pod)
        self.delete_job(job_name)
        if rc != 0 or not touch_ok or code != 0:
            return None, (f"exec rc={rc} touch={touch_ok}({touch_err}) "
                          f"exit={code} err="
                          f"{tail(err.decode(errors='replace') if isinstance(err, bytes) else err)}")
        try:
            return json.loads(out.decode("utf-8")), ""
        except (json.JSONDecodeError, UnicodeDecodeError) as exc:
            return None, f"inspect.json parse: {exc!r}"

    def make_pvc(self, claim):
        manifest = {
            "apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": {"name": claim},
            "spec": {"accessModes": ["ReadWriteOncePod"],
                     "storageClassName": "standard",
                     "resources": {"requests": {"storage": "1Gi"}}},
        }
        rc, _out, err = self.apply_manifest(manifest, namespace=APP_NS)
        if rc != 0:
            return False, f"apply rc={rc} err={tail(err)}"
        return True, "applied; binds on first consumer (WaitForFirstConsumer)"

    def backup_phase(self):
        ok_cm, cm_detail = self.ensure_scripts_configmap()
        if not ok_cm:
            return self.check("backup_job_complete", "AC1", False,
                              f"configmap: {cm_detail}")
        ok_apply, detail = self.render_and_apply_job(
            "hdb304-backup", ORIG_CLAIM, True,
            ["--mode", "backup", "--src", "/data", "--scratch", "/scratch"])
        if not ok_apply:
            return self.check("backup_job_complete", "AC1", False,
                              f"apply failed: {detail}")
        pod, phase = self.wait_job_pod_running("hdb304-backup")
        if not pod:
            self.delete_job("hdb304-backup")
            return self.check("backup_job_complete", "AC1", False,
                              f"no job pod (phase={phase})")
        line, logs = self.wait_log_line(pod, "BACKUP_READY")
        if line is None:
            diag = self.pod_diagnostics(pod)
            self.delete_job("hdb304-backup")
            return self.check(
                "backup_job_complete", "AC1", False,
                f"no BACKUP_READY from pod {pod}; logs={tail(logs, 500)}; {diag}")
        match = re.search(r"sha256=([0-9a-f]{64})", line)
        announced = match.group(1) if match else None
        rc, tar_out, tar_err = self.exec_cat(pod, "/scratch/backup.tar.gz")
        rc_sum, sum_out, _e = self.exec_cat(
            pod, "/scratch/backup-summary.json")
        touch_ok, touch_err = (False, "skipped")
        code = None
        if rc == 0:
            touch_ok, touch_err = self.exec_touch(pod, "/scratch/.release")
            if touch_ok:
                code = self.wait_job_done("hdb304-backup", pod)
        self.delete_job("hdb304-backup")
        extracted_sha = sha256_bytes(tar_out) if rc == 0 else None
        summary = {}
        if rc_sum == 0:
            try:
                summary = json.loads(sum_out.decode("utf-8"))
            except (json.JSONDecodeError, UnicodeDecodeError):
                summary = {}
        ok = (rc == 0 and bool(tar_out) and announced is not None
              and extracted_sha == announced
              and summary.get("tarSha256") in (None, announced)
              and touch_ok and code == 0)
        if ok:
            self.tar_sha = announced
            self.tar_bytes = tar_out
            (self.work / "backup.tar.gz").write_bytes(tar_out)
            self.host["backup"] = {
                "tarSha256": announced, "tarBytes": len(tar_out),
                "manifestFiles": summary.get("manifestFiles"),
                "jobPod": pod,
            }
        err_text = tar_err.decode(errors="replace") \
            if isinstance(tar_err, bytes) else tar_err
        return self.check(
            "backup_job_complete", "AC1", ok,
            f"pod={pod} BACKUP_READY sha256={announced}; "
            f"extracted-bytes={len(tar_out)} extracted-sha256="
            f"{extracted_sha} match={extracted_sha == announced}; "
            f"summary={summary}; release-touch={touch_ok}({touch_err}) "
            f"job-exit={code} exec-rc={rc} err={tail(err_text)}")

    def host_verify_and_encrypt(self):
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM

        staging = self.work / "staging"
        staging.mkdir(parents=True, exist_ok=True)
        try:
            with tarfile.open(fileobj=io.BytesIO(self.tar_bytes),
                              mode="r:gz") as tar:
                tar.extractall(staging, filter="data")
            manifest = VOLUME_JOB.verify_manifest(staging)
            db_path = staging / VOLUME_JOB.DB_REL
            integrity = VOLUME_JOB.sqlite_integrity(db_path) \
                if db_path.is_file() else "missing"
            self.dump_pre = VOLUME_JOB.dump_journal(db_path) \
                if db_path.is_file() else None
        except Exception as exc:
            return self.check("backup_encrypted_hostside", "AC1", False,
                              f"host manifest validation failed: {exc!r}")
        tasks = sorted((staging / "backlog" / "tasks").glob("task-*.md"))
        task1 = next((p for p in tasks
                      if p.name.lower().startswith("task-1")), None)
        evidence_file = staging / "backlog" / ".evidence" / \
            f"{self.task_id}.json" if self.task_id else None
        self.task1_rel = task1.relative_to(staging).as_posix() if task1 else None
        self.task1_staged_sha = sha256_file(task1) if task1 else None
        self.evidence_rel = evidence_file.relative_to(staging).as_posix() \
            if evidence_file and evidence_file.is_file() else None
        self.evidence_staged_sha = sha256_file(evidence_file) \
            if self.evidence_rel else None
        self.key = os.urandom(32)
        self.key_fingerprint = sha256_bytes(self.key)
        nonce = os.urandom(12)
        ciphertext = AESGCM(self.key).encrypt(nonce, self.tar_bytes, GCM_AAD)
        self.enc_bytes = nonce + ciphertext
        self.enc_sha = sha256_bytes(self.enc_bytes)
        enc_path = self.work / "backup.tar.gz.enc"
        enc_path.write_bytes(self.enc_bytes)
        os.chmod(enc_path, 0o600)
        roundtrip_ok = AESGCM(self.key).decrypt(
            self.enc_bytes[:12], self.enc_bytes[12:], GCM_AAD) == self.tar_bytes
        ops = (self.dump_pre or {}).get("operations") or {}
        ok = (integrity == "ok" and roundtrip_ok and task1 is not None
              and bool(self.evidence_rel) and ops.get("count", 0) > 0)
        self.host["encryption"] = {
            "mechanism": "AES-256-GCM host-side (python cryptography AESGCM) "
                         "after host manifest verification; ephemeral "
                         "32-byte key generated in the exercise host "
                         "process, never sent to the cluster; nonce 12 "
                         "bytes prepended; AAD=b'hdb304-backup-v1'",
            "inJobEncryption": "NOT_RUN: python:3.12-slim carries no "
                               "cryptography module; tar crossed to the "
                               "host in clear over local kubectl exec "
                               "(same boundary as HDB-299)",
            "keySha256Fingerprint": self.key_fingerprint,
            "ciphertextSha256": self.enc_sha,
            "ciphertextBytes": len(self.enc_bytes),
            "plaintextTarSha256": self.tar_sha,
            "plaintextTarBytes": len(self.tar_bytes),
        }
        return self.check(
            "backup_encrypted_hostside", "AC1", ok,
            f"manifest-files={len(manifest['files'])} "
            f"sqlite-integrity={integrity} task1={self.task1_rel} "
            f"sha={self.task1_staged_sha} evidence={self.evidence_rel} "
            f"sha={self.evidence_staged_sha} journal-ops={ops.get('count')}; "
            f"AES-256-GCM ciphertext-sha256={self.enc_sha} "
            f"bytes={len(self.enc_bytes)} key-fingerprint="
            f"{self.key_fingerprint} roundtrip={roundtrip_ok}")

    def decrypt_backup(self):
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM
        return AESGCM(self.key).decrypt(
            self.enc_bytes[:12], self.enc_bytes[12:], GCM_AAD)

    def _inspect_compare(self, inspected):
        files = {f["path"]: f["sha256"]
                 for f in inspected.get("files") or []}
        journal = inspected.get("journal") or {}
        pre = self.dump_pre or {}
        task_ok = files.get(self.task1_rel) == self.task1_staged_sha
        evidence_ok = files.get(self.evidence_rel) == self.evidence_staged_sha
        journal_ok = (
            journal.get("integrity_check") == "ok"
            and (journal.get("operations") or {}).get("sha256")
            == (pre.get("operations") or {}).get("sha256")
            and (journal.get("audit_outbox") or {}).get("sha256")
            == (pre.get("audit_outbox") or {}).get("sha256")
            and (journal.get("operational_receipts") or {}).get("sha256")
            == (pre.get("operational_receipts") or {}).get("sha256")
        )
        return files, task_ok, evidence_ok, journal_ok

    def _run_restore_job(self, job_name, claim, tar_bytes, expected_sha):
        ok_apply, detail = self.render_and_apply_job(
            job_name, claim, False,
            ["--mode", "restore", "--dst", "/data", "--scratch", "/scratch"],
            expected_sha=expected_sha)
        if not ok_apply:
            return None, f"apply failed: {detail}"
        pod, phase = self.wait_job_pod_running(job_name)
        if not pod:
            self.delete_job(job_name)
            return None, f"no pod (phase={phase})"
        stream_rc, stream_err = self.exec_stream_tar(pod, tar_bytes)
        touch_ok, touch_err = self.exec_touch(pod, "/scratch/.incoming-ready")
        code = self.wait_job_done(job_name, pod) \
            if (stream_rc == 0 and touch_ok) else None
        _rc, logs, _e = self.kubectl(
            "logs", f"pod/{pod}", "-n", APP_NS, timeout=120, record=False)
        self.delete_job(job_name)
        return code, (f"pod={pod} stream-rc={stream_rc}({stream_err}) "
                      f"touch={touch_ok}({touch_err}) exit={code} "
                      f"logs={tail(logs, 400)}")

    def restore_to_new_pvc(self):
        ok_pvc, pvc_detail = self.make_pvc(RESTORED_CLAIM)
        if not ok_pvc:
            return self.check("restore_job_complete", "AC1", False,
                              f"restored PVC: {pvc_detail}")
        try:
            plain = self.decrypt_backup()
            host_ok = sha256_bytes(plain) == self.tar_sha
        except Exception as exc:
            return self.check("restore_job_complete", "AC1", False,
                              f"host decrypt failed: {exc!r}")
        code, detail = self._run_restore_job(
            "hdb304-restore", RESTORED_CLAIM, plain, self.tar_sha)
        restored_ok = code == 0 and "RESTORE_OK" in detail and host_ok
        if not self.check(
                "restore_job_complete", "AC1", restored_ok,
                f"new PVC {RESTORED_CLAIM} ({pvc_detail}); host decrypt "
                f"sha-match={host_ok}; job exit={code}; {detail}"):
            return False
        inspected, insp_err = self.run_inspect(
            RESTORED_CLAIM, "hdb304-inspect-restored")
        if inspected is None:
            return self.check("restored_files_and_journal_match", "AC1",
                              False, f"inspect failed: {insp_err}")
        files, task_ok, evidence_ok, journal_ok = \
            self._inspect_compare(inspected)
        no_sidecars = not any(p.endswith(("-wal", "-shm")) for p in files)
        no_mutex = not any(p.endswith(".mutex") or ".mutex/" in p
                           for p in files)
        self.phases["inspect_restored"] = {
            "files": len(files),
            "task1Sha256": files.get(self.task1_rel),
            "evidenceSha256": files.get(self.evidence_rel),
        }
        return self.check(
            "restored_files_and_journal_match", "AC1",
            task_ok and evidence_ok and journal_ok and no_sidecars
            and no_mutex,
            f"inspect {RESTORED_CLAIM} files={len(files)} "
            f"task1-match={task_ok} evidence-match={evidence_ok} "
            f"journal-match={journal_ok} sidecars-absent={no_sidecars} "
            f"mutex-absent={no_mutex} err={insp_err!r}")

    def verify_task_on_tunnel(self):
        if not self.tunnel_up():
            return False, "port-forward did not reach /readyz; " + self.tunnel_diag()
        details = []
        ok = True
        try:
            status, body = self.http_tunnel("GET", f"/api/tasks/{self.task_id}")
            task = json.loads(body) if status == 200 else {}
            ok = ok and status == 200
            details.append(f"GET task1={status}")
            for key in ("id", "title", "description", "status"):
                if task.get(key) is None:
                    ok = False
                    details.append(f"task1.{key} missing")
            title_ok = (task.get("title") == TASK_TITLE
                        and task.get("id") == self.task_id)
            ok = ok and title_ok
            details.append(f"task1 id+title={title_ok} title={task.get('title')!r}")
            crit_ok = CRITERION_TEXT in json.dumps(task)
            ok = ok and crit_ok
            details.append(f"criterion-present={crit_ok}")
            status, body = self.http_tunnel(
                "GET", f"/api/tasks/{self.task_id}/evidence")
            ev_ok = (status == 200 and EVIDENCE_PRODUCER in body
                     and CRITERION_TEXT in body and '"pass"' in body)
            ok = ok and ev_ok
            details.append(f"GET evidence={status} producer+pass={ev_ok}")
            status, body = self.http_tunnel(
                "GET", f"/api/tasks/{self.task_id}/eligibility")
            elig = json.loads(body) if status == 200 else {}
            seeded = self.claim_response or {}
            claim_ok = (status == 200
                        and elig.get("claimHolderSubject") == seeded.get("holderSubject")
                        and elig.get("claimGeneration") == seeded.get("generation"))
            ok = ok and claim_ok
            details.append(
                f"GET eligibility={status} holder={elig.get('claimHolderSubject')!r} "
                f"generation={elig.get('claimGeneration')} match={claim_ok}")
        except (OSError, http.client.HTTPException,
                json.JSONDecodeError) as exc:
            ok = False
            details.append(f"exception={exc!r}")
        finally:
            self.tunnel_down()
        return ok, "; ".join(details)

    def deploy_restored_and_reconcile(self):
        rc, out, err = self.helm(
            *self.chart_argv("upgrade", False,
                             existing_claim=RESTORED_CLAIM, wait=True),
            timeout=900)
        if rc != 0:
            return self.check(
                "service_reconciles_on_new_pvc_before_writes", "AC1", False,
                f"helm upgrade (OCI) rc={rc} out={tail(out)} err={tail(err)}")
        ready, rdetail = self.rollout_ready()
        claim, _rep = self.deployment_claim()
        image = self.deployment_image()
        if not ready or claim != RESTORED_CLAIM:
            return self.check(
                "service_reconciles_on_new_pvc_before_writes", "AC1", False,
                f"rollout {rdetail}; claim={claim} image={image}")
        ok, detail = self.verify_task_on_tunnel()
        self.phases["restored_deployment"] = {
            "deploymentImage": image, "claim": claim,
            "helmHistory": self.helm_history_text(),
        }
        return self.check(
            "service_reconciles_on_new_pvc_before_writes", "AC1",
            ok and image == self.node_image_ref(),
            f"helm upgrade existingClaim={RESTORED_CLAIM} bootstrap=false "
            f"from OCI chart rc={rc}; claim={claim} image={image}; {detail}")

    def write_after_verify(self):
        if not self.tunnel_up():
            return self.check("write_accepted_after_verify", "AC1", False,
                              "port-forward down; " + self.tunnel_diag())
        details = []
        ok = True
        new_id = None
        try:
            status, body = self.http_tunnel("POST", "/api/tasks", {
                "title": TASK2_TITLE,
                "description": "Creada tras la restauracion verificada (HDB-304)",
            })
            new_id = find_task_id(json.loads(body)) \
                if status in (200, 201) else None
            ok = ok and status in (200, 201) and bool(new_id)
            details.append(f"POST /api/tasks={status} id={new_id}")
            if new_id:
                status, body = self.http_tunnel("GET", f"/api/tasks/{new_id}")
                ok = ok and status == 200 and TASK2_TITLE in body
                details.append(f"GET new task={status} title-present="
                               f"{TASK2_TITLE in body}")
        except (OSError, http.client.HTTPException,
                json.JSONDecodeError) as exc:
            ok = False
            details.append(f"exception={exc!r}")
        finally:
            self.tunnel_down()
        self.host["postRestoreWrite"] = {"id": new_id, "accepted": ok}
        self.task2_id = new_id
        return self.check("write_accepted_after_verify", "AC1", ok,
                          "; ".join(details))

    def rollback_release(self):
        history_before = self.helm_history_text()
        rc, out, err = self.helm(
            "rollback", RELEASE, "1", "-n", APP_NS,
            "--wait", "--timeout=300s", timeout=900)
        if rc != 0:
            return self.check(
                "rollback_to_install_revision", "AC1", False,
                f"helm rollback boards 1 rc={rc} out={tail(out)} "
                f"err={tail(err)} history-before={history_before}")
        ready, rdetail = self.rollout_ready()
        claim, _rep = self.deployment_claim()
        image = self.deployment_image()
        ok_content, content_detail = self.verify_task_on_tunnel()
        self.phases["rollback"] = {
            "deploymentImage": image, "claim": claim,
            "helmHistory": self.helm_history_text(),
            "historyBefore": history_before,
        }
        ok = (ready and claim == ORIG_CLAIM
              and image == self.node_image_ref() and ok_content)
        return self.check(
            "rollback_to_install_revision", "AC1", ok,
            f"helm rollback boards 1 --wait rc={rc}; rollout {rdetail}; "
            f"claim={claim} (install revision points at the original PVC) "
            f"image={image}; content: {content_detail}")

    def uninstall_preserves(self):
        rc, out, err = self.helm("uninstall", RELEASE, "-n", APP_NS,
                                 timeout=600)
        if rc != 0:
            return self.check("uninstall_keeps_pvc_and_data", "AC1", False,
                              f"helm uninstall rc={rc} out={tail(out)} "
                              f"err={tail(err)}")
        dep_gone = False
        deadline = time.time() + 180
        while time.time() < deadline and not dep_gone:
            rc_dep, _o, _e = self.kubectl(
                "get", "deployment", FULLNAME, "-n", APP_NS,
                timeout=120, record=False)
            dep_gone = rc_dep != 0
            if not dep_gone:
                time.sleep(3)
        info = self.pvc_info(ORIG_CLAIM)
        restored_info = self.pvc_info(RESTORED_CLAIM)
        keep = ((info or {}).get("annotations") or {}).get(
            "helm.sh/resource-policy")
        pvc_ok = (dep_gone and info is not None
                  and info.get("uid") == self.pvc_uid_orig
                  and info.get("volume") == self.pvc_volume_orig
                  and keep == "keep" and restored_info is not None)
        self.phases["after_uninstall"] = {
            "helmRc": rc, "deploymentGone": dep_gone,
            "origPvc": info, "restoredPvcExists": restored_info is not None,
        }
        if not self.check(
                "uninstall_keeps_pvc", "AC1", pvc_ok,
                f"helm uninstall rc={rc}; deployment gone={dep_gone}; chart "
                f"PVC {ORIG_CLAIM} uid={(info or {}).get('uid')} "
                f"(install {self.pvc_uid_orig}) volume="
                f"{(info or {}).get('volume')} (install "
                f"{self.pvc_volume_orig}) keep={keep!r}; restored PVC "
                f"exists={restored_info is not None}"):
            return False
        inspected, insp_err = self.run_inspect(
            ORIG_CLAIM, "hdb304-inspect-after-uninstall")
        if inspected is None:
            return self.check("uninstall_preserves_data", "AC1", False,
                              f"inspect after uninstall failed: {insp_err}")
        files, task_ok, evidence_ok, journal_ok = \
            self._inspect_compare(inspected)
        return self.check(
            "uninstall_preserves_data", "AC1",
            task_ok and evidence_ok and journal_ok,
            f"inspect {ORIG_CLAIM} AFTER helm uninstall: task1-match="
            f"{task_ok} evidence-match={evidence_ok} journal-match="
            f"{journal_ok} files={len(files)} err={insp_err!r}; note the "
            "original PVC predates the post-restore write (that write "
            "lives on the restored PVC)")

    # -- cleanup and receipt ----------------------------------------------

    def cleanup(self):
        self.tunnel_down()
        detail = ""
        if self.cluster_created:
            rc, _o, err = self.run(
                ["kind", "delete", "cluster", "--name", CLUSTER,
                 "--kubeconfig", str(self.kubeconfig)], timeout=600)
            detail += f"kind delete rc={rc} err={tail(err)}; "
            if rc != 0:
                # A node container that ignores SIGTERM can fail the
                # first delete after a SIGKILL; a second delete then
                # removes the exited node and the kubeconfig entry.
                time.sleep(5)
                rc2, _o2, err2 = self.run(
                    ["kind", "delete", "cluster", "--name", CLUSTER,
                     "--kubeconfig", str(self.kubeconfig)], timeout=600)
                detail += f"kind delete retry rc={rc2} err={tail(err2)}; "
        rc, out, err = self.run(["kind", "get", "clusters"], timeout=120)
        cluster_gone = CLUSTER not in (out or "").split()
        self.check("cleanup_cluster_deleted", "AC1", cluster_gone,
                   detail + f"kind get clusters contains {CLUSTER}: "
                            f"{not cluster_gone} ({tail(out)})")
        self.cluster_created = False
        reg_rc, _o, _e = self.run(
            ["podman", "rm", "-f", REGISTRY_CONTAINER], timeout=300)
        rc, out, _e = self.run([
            "podman", "ps", "-a", "--format", "{{.Names}}",
            "--filter", f"name={REGISTRY_CONTAINER}"], timeout=120)
        registry_gone = REGISTRY_CONTAINER not in (out or "")
        self.check("cleanup_registry_stopped", "AC1", registry_gone,
                   f"podman rm -f rc={reg_rc}; ps-filter still lists it: "
                   f"{not registry_gone}")
        self.registry_started = False
        img_detail = []
        refs = [self.local_tag] + list(self.push_refs) + [
            f"127.0.0.1:{self.registry_port}/{MAINT_REPO}:{APP_IMAGE_TAG}"]
        for ref in [r for r in refs if r]:
            rc, _o, err = self.run(["podman", "rmi", "-f", ref], timeout=300)
            img_detail.append(f"rmi {ref} rc={rc}")
        rc, out, _e = self.run(
            ["podman", "images", "--format", "{{.Repository}}:{{.Tag}}"],
            timeout=120)
        leftover = [line for line in (out or "").splitlines()
                    if "hdb304" in line]
        self.check("cleanup_local_images", "AC1", not leftover,
                   "; ".join(img_detail) + f"; leftover-hdb304-tags={leftover}")
        rc, out, _e = self.run([
            "podman", "ps", "-a", "--format", "{{.Names}}",
            "--filter", "name=hdb304"], timeout=120)
        ours_gone = "hdb304" not in (out or "")
        rc_net, out_net, _e = self.run(
            ["podman", "network", "inspect", "kind"], timeout=120)
        ours_attached = None
        total = None
        if rc_net == 0:
            try:
                data = json.loads(out_net)
                entry = data[0] if isinstance(data, list) else data
                containers = entry.get("containers") or {}
                total = len(containers)
                names = [str((v or {}).get("name", ""))
                         if isinstance(v, dict) else str(v)
                         for v in containers.values()]
                ours_attached = [n for n in names if "hdb304" in n]
            except (json.JSONDecodeError, TypeError, IndexError):
                pass
        self.check(
            "cleanup_kind_network", "AC1",
            ours_gone and ours_attached == [],
            f"podman ps name=hdb304 empty={ours_gone}; kind network "
            f"inspect rc={rc_net}; attached total={total} ours="
            f"{ours_attached} (shared provider network intentionally "
            "left in place)")

    def finish(self):
        checks = self.checks
        passed = sum(1 for c in checks if c["status"] == "PASS")
        ac1 = all(c["status"] == "PASS" for c in checks if c["ac"] == "AC1")
        ac2 = all(c["status"] == "PASS" for c in checks if c["ac"] == "AC2")
        receipt = {
            "task": "HDB-304",
            "builtAt": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "sourceSha": self.source_sha,
            "binarySha256": self.host.get("binarySha256"),
            "buildReceiptSha256": self.host.get("buildReceiptSha256"),
            "image": {
                "repository": self.node_repo(),
                "manifestDigest": self.image_digest,
                "localTag": self.local_tag,
                "binarySha256": self.binary_sha,
                "pullSource": "local registry:2 sibling on the kind network "
                              "(host loopback publish for podman push); node "
                              "pulled by digest via containerd mirror "
                              "http://registry:5000 (see kind-config.yaml)",
            },
            "chart": {
                "name": "hodei-boards",
                "version": self.chart_version,
                "ociRef": self.oci_chart_ref(),
                "digest": self.chart_digest,
                "packageFile": (self.chart_package.name
                                if self.chart_package else None),
                "pulledFile": (self.chart_pulled.name
                               if self.chart_pulled else None),
                "installSource": "helm install/upgrade from the OCI chart "
                                 "reference with --plain-http against the "
                                 "loopback laboratory registry",
            },
            "maintenanceImage": {
                "repository": f"{REGISTRY_ALIAS}:5000/{MAINT_REPO}",
                "manifestDigest": self.maint_digest,
                "base": MAINT_BASE_IMAGE,
            },
            "promotionGate": {
                "script": "deploy/promotion/check_promotion.py",
                "gather": "deploy/promotion/gather_snapshot.py",
                "positive": self.gate_positive_entry,
                "negatives": [{
                    "case": e["case"], "rc": e["rc"],
                    "verdict": e["verdict"],
                    "failedCodes": e["failedCodes"],
                    "notRunCodes": e["notRunCodes"],
                } for e in self.gate_negatives],
                "offlineUnitTests": self.host.get("gateUnitTests"),
            },
            "flux": self.flux_info,
            "platform": {
                "provider": "podman (KIND_EXPERIMENTAL_PROVIDER=podman)",
                "cluster": CLUSTER,
                "namespace": APP_NS,
                "cni": "kindnetd (kind default, disableDefaultCNI=false); "
                       "NetworkPolicy enforcement NOT_RUN under kindnetd",
                "storage": "kind bundled local-path provisioner "
                           "(rancher.io/local-path, StorageClass standard); "
                           "PVCs ReadWriteOncePod 1Gi (non-CSI provisioner)",
                "podSecurity": "enforce=restricted on app namespace",
            },
            "host": self.host,
            "chartValidation": self.host.get("chartValidation"),
            "phases": self.phases,
            "taskIds": {"task1": self.task_id, "task2": self.task2_id},
            "checks": checks,
            "commands": self.commands,
            "result": {
                "total": len(checks), "passed": passed,
                "AC1": "PASS" if ac1 else "FAIL",
                "AC2": "PASS" if ac2 else "FAIL",
            },
            "notRun": [
                "External OCI registry push (authorized destination with "
                "credentials): NOT_RUN; chart and image were pushed to a "
                "loopback registry:2 laboratory registry only, by digest.",
                "Real Flux reconciliation: NOT_RUN; no Flux controllers are "
                "installed in the kind cluster. The pinned Flux manifest "
                "(flux-pinned.yaml) was rendered by digest/version and "
                "client-dry-run parsed only.",
                "NetworkPolicy enforcement by the CNI: NOT_RUN; kindnetd "
                "does not enforce NetworkPolicy. The gate verifies the "
                "policy structurally and reports enforcement NOT_RUN; "
                "--strict denies promotion until a real CNI evidences it.",
                "Real CSI driver ReadWriteOncePod (NodePublish "
                "single-writer): NOT_RUN; storage is kind's bundled "
                "local-path provisioner (rancher.io/local-path), a "
                "non-CSI provisioner verified as provisioner only.",
                "Encryption inside the maintenance Job: NOT_RUN (same "
                "boundary as HDB-299; host-side AES-256-GCM).",
                "Team profile, multi-node cluster, docker provider: NOT_RUN; "
                "private profile on kind/podman only, as in HDB-297/299/301.",
            ],
        }
        (self.evidence / "receipt.json").write_text(
            json.dumps(receipt, indent=2, sort_keys=True) + "\n")
        print(f"HDB304 exercise: {passed}/{len(checks)} PASS "
              f"AC1={'PASS' if ac1 else 'FAIL'} "
              f"AC2={'PASS' if ac2 else 'FAIL'} (work kept at {self.work})")
        return ac1 and ac2


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", required=True)
    parser.add_argument("--build-receipt", required=True)
    parser.add_argument("--evidence-dir", default=str(EVIDENCE_DEFAULT))
    parser.add_argument("--keep-work", action="store_true")
    args = parser.parse_args(argv)
    runner = Runner(args)
    ok = False
    try:
        ok = runner.host_probe()
        if ok:
            ok = runner.gate_unit_tests()
        if ok:
            ok = runner.build_image()
        if ok:
            ok = runner.create_cluster()
        if ok:
            ok = runner.start_registry()
        if ok:
            ok = runner.push_images()
        if ok:
            ok = runner.chart_oci()
        if ok:
            ok = runner.install_from_oci()
        if ok:
            ok = runner.seed_task()
        if ok:
            ok = runner.gate_positive()
        if ok:
            ok = runner.gate_negative_digest()
        if ok:
            ok = runner.gate_negative_broad_credentials()
        if ok:
            ok = runner.gate_negative_networkpolicy_missing()
        if ok:
            ok = runner.gate_negative_networkpolicy_selector()
        if ok:
            ok = runner.gate_negative_csi()
        if ok:
            ok = runner.gate_negative_strict()
        if ok:
            ok = runner.render_flux()
        if ok:
            ok = runner.scale_to_zero("writer_stopped_before_backup")
        if ok:
            ok = runner.backup_phase()
        if ok:
            ok = runner.host_verify_and_encrypt()
        if ok:
            ok = runner.restore_to_new_pvc()
        if ok:
            ok = runner.deploy_restored_and_reconcile()
        if ok:
            ok = runner.write_after_verify()
        if ok:
            ok = runner.rollback_release()
        if ok:
            ok = runner.uninstall_preserves()
    except Exception as exc:  # fail closed: record, still clean up
        import traceback
        runner.check("exercise_exception", "AC1", False,
                     traceback.format_exc()[-600:])
        ok = False
    finally:
        try:
            runner.cleanup()
        except Exception as exc:
            runner.check("cleanup_exception", "AC1", False, repr(exc))
    finished = runner.finish()
    if not args.keep_work:
        shutil.rmtree(runner.work, ignore_errors=True)
    return 0 if (ok and finished) else 1


if __name__ == "__main__":
    sys.exit(main())
