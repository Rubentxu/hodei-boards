#!/usr/bin/env python3
"""Ephemeral Kubernetes backup/restore rehearsal for HDB-299 (KUBE-14).

Reproducible live exercise built on the HDB-297 harness (kind
``hdb299`` on the Podman provider, local ``registry:2`` pushed by
digest, private Helm chart under PodSecurity ``restricted``,
port-forward tunnel). The app is seeded with confirmed writes (a
task with an acceptance criterion, criterion evidence, a claim for
a named actor and a second task), the single writer is scaled to
0 and verified gone, and the separate maintenance Job in
``deploy/backup-job/`` (Python + tar, mounted read-only on the
claim) stages a consistent copy of the volume. The tar leaves the
cluster through ``kubectl exec`` to the exercise host, its manifest
is verified on the host and it is encrypted there with AES-256-GCM
under an ephemeral key (the maintenance image has no
``cryptography`` module; see deploy/backup-job/README.md). The
restore then targets a NEW claim with the same StorageClass: the
host decrypts and re-verifies before anything enters the cluster,
and the restore Job re-checks the tar SHA-256, the empty
destination, the manifest and the SQLite integrity before
installing. Only after in-volume journal digests match the backup
and the service (deployed with ``persistence.existingClaim``)
reconciles task/evidence/claim over the tunnel is a new write
accepted. Negatives: a byte flipped in the ciphertext (GCM tag),
a byte flipped in the plaintext tar (Job SHA-256 guard) and an
occupied destination (sentinel) are all rejected with the original
volume untouched and the service never reopened on an unverified
target. RTO (writer-stop start to reconciled service on the
restored volume) and RPO (confirmed writes before the stop that
survive; a write attempted during the stop must be impossible)
are measured with real timestamps. Everything created here is
destroyed in cleanup (kind cluster ``hdb299``, local registry,
local image tags, ephemeral key and copies in the workdir).

The binary must come from scripts/build_once.py (HDB-279):

  CARGO_BUILD_JOBS=2 python3 scripts/build_once.py \
    --expect-sha "$(git rev-parse HEAD)" --receipt target/hdb279-receipt.json
  python3 compat/evidence/hdb-299/run_backup_exercise.py \
    --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
    --build-receipt target/hdb279-receipt.json

Exit 0: every check PASS and cleanup verified. Exit 1: a check
failed (cleanup still ran and is recorded).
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
import sqlite3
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
CLUSTER = "hdb299"
CONTEXT = f"kind-{CLUSTER}"
NODE_CONTAINER = f"{CLUSTER}-control-plane"
REGISTRY_CONTAINER = "hdb299-registry"
REGISTRY_ALIAS = "registry"
REGISTRY_REPO = "hodei-boards/image"
MAINT_REPO = "hodei-boards/maintenance"
REGISTRY_IMAGE = "docker.io/library/registry:2"
MAINT_BASE_IMAGE = "docker.io/library/python:3.12-slim"
APP_NS = "hodei-boards"
RELEASE = "boards"
FULLNAME = "boards-hodei-boards"
ORIG_CLAIM = f"{FULLNAME}-data"
RESTORED_CLAIM = f"{FULLNAME}-data-restored"
NEG1_CLAIM = f"{FULLNAME}-data-neg1"
NEG2_CLAIM = f"{FULLNAME}-data-neg2"
TASK_TITLE = "HDB-299 ensayo: tarea a respaldar"
TASK2_TITLE = "HDB-299 ensayo: segunda escritura confirmada"
TASK3_TITLE = "HDB-299 ensayo: tarea tras restaurar"
CRITERION_TEXT = "La tarea respaldada se relee tras restaurar"
EVIDENCE_PRODUCER = "hdb299-exercise"
CLAIM_ACTOR = "hdb299-agent"
GCM_AAD = b"hdb299-backup-v1"
MIN_MEM_AVAILABLE_KB = 20 * 1024 * 1024
TOKEN_RE = re.compile(r"__[A-Z0-9_]+__")


def load_volume_job_module():
    spec = importlib.util.spec_from_file_location(
        "hdb299_volume_job", JOB_DIR / "volume_job.py"
    )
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


def iso(epoch):
    return datetime.fromtimestamp(epoch, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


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
name: hdb299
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
        self.work = Path(tempfile.mkdtemp(prefix="hdb299-"))
        self.checks = []
        self.commands = []
        self.host = {}
        self.kubeconfig = self.work / "kubeconfig"
        self.registry_port = free_port()
        self.tunnel_port = free_port()
        while self.tunnel_port == self.registry_port:
            self.tunnel_port = free_port()
        self.tunnel_proc = None
        self.tunnel_log = None
        self.cluster_created = False
        self.registry_started = False
        self.image_manifest_digest = None
        self.maint_image_digest = None
        self.local_tag = None
        self.push_refs = []
        self.source_sha = None
        self.timings = {}
        self.task_id = None
        self.task2_id = None
        self.claim_response = None
        self.snapshot = {}
        self.tar_sha = None
        self.tar_bytes = None
        self.enc_bytes = None
        self.enc_sha = None
        self.key = None
        self.key_fingerprint = None
        self.dump_pre = None
        self.staging_pre = None
        self.task1_rel = None
        self.task1_staged_sha = None
        self.evidence_rel = None
        self.evidence_staged_sha = None
        self.orig_volume = None

    def env(self, extra=None):
        env = dict(os.environ)
        env["KUBECONFIG"] = str(self.kubeconfig)
        env["KIND_EXPERIMENTAL_PROVIDER"] = "podman"
        if extra:
            env.update(extra)
        return env

    def run(self, argv, timeout=300, env_extra=None, input_text=None, record=True):
        argv = [str(a) for a in argv]
        if record:
            self.commands.append(" ".join(argv))
        try:
            proc = subprocess.run(
                argv, cwd=str(REPO), env=self.env(env_extra),
                input=input_text, stdout=subprocess.PIPE,
                stderr=subprocess.PIPE, text=True, timeout=timeout,
                check=False,
            )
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
                timeout=timeout, check=False,
            )
            return proc.returncode, proc.stdout, proc.stderr
        except subprocess.TimeoutExpired:
            return 124, b"", b"<TIMEOUT>"
        except OSError as exc:
            return 127, b"", str(exc).encode()

    def kubectl(self, *args, timeout=300, record=True):
        return self.run(["kubectl", "--context", CONTEXT, *args],
                        timeout=timeout, record=record)

    def check(self, check_id, ac, ok, detail):
        self.checks.append({
            "id": check_id, "ac": ac,
            "status": "PASS" if ok else "FAIL", "detail": detail,
        })
        print(f"{'PASS' if ok else 'FAIL'} [{ac}] {check_id}: {detail}", flush=True)
        return ok

    # -- probes -----------------------------------------------------------

    def host_probe(self):
        mem_kb = None
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemAvailable:"):
                mem_kb = int(line.split()[1])
        _rc, kind_out, _e = self.run(["kind", "version"], timeout=60)
        _rc, kubectl_out, _e = self.run(
            ["kubectl", "version", "--client", "-o", "json"], timeout=60)
        _rc, helm_out, _e = self.run(["helm", "version", "--short"], timeout=60)
        _rc, podman_out, _e = self.run(["podman", "--version"], timeout=60)
        _rc, sha_out, _e = self.run(["git", "rev-parse", "HEAD"], timeout=60)
        self.source_sha = sha_out.strip() or None
        try:
            git_tree_dirty = bool(self.run(
                ["git", "status", "--porcelain"], timeout=60)[1].strip())
        except Exception:
            git_tree_dirty = None
        self.host = {
            "memAvailableKb": mem_kb,
            "kind": kind_out.strip().splitlines()[0] if kind_out.strip() else "",
            "kubectlClient": kubectl_out.strip()[:200],
            "helm": helm_out.strip(),
            "podman": podman_out.strip(),
            "openssl": self.run(["openssl", "version"], timeout=60)[1].strip(),
            "pythonCryptographyHost": self._host_crypto_version(),
            "sourceSha": self.source_sha,
            "gitTreeDirtyAtStart": git_tree_dirty,
            "binarySha256": sha256_file(self.args.binary),
            "buildReceiptSha256": sha256_file(self.args.build_receipt),
        }
        ok = mem_kb is not None and mem_kb >= MIN_MEM_AVAILABLE_KB
        detail = (
            f"MemAvailable={mem_kb} kB (threshold {MIN_MEM_AVAILABLE_KB}); "
            f"kind={self.host['kind']}; helm={self.host['helm']}; "
            f"podman={self.host['podman']}"
        )
        return self.check("host_probe", "AC1", ok, detail)

    def _host_crypto_version(self):
        try:
            import cryptography
            return cryptography.__version__
        except Exception as exc:  # host encryption would be impossible
            return f"unavailable: {exc}"

    def apply_manifest(self, obj, namespace=None):
        argv = ["kubectl", "--context", CONTEXT, "apply", "-f", "-"]
        if namespace:
            argv += ["-n", namespace]
        return self.run(argv, timeout=120, input_text=json.dumps(obj) + "\n")

    def apply_text(self, text, namespace=None):
        argv = ["kubectl", "--context", CONTEXT, "apply", "-f", "-"]
        if namespace:
            argv += ["-n", namespace]
        return self.run(argv, timeout=120, input_text=text)

    # -- build, registry, cluster ----------------------------------------

    def build_image(self):
        rev12 = (self.source_sha or "unknown")[:12]
        stage = Path(tempfile.mkdtemp(prefix="hdb299-oci-stage-"))
        try:
            shutil.copy2(self.args.binary, stage / "hodei-boards")
            for src, name in (
                (REPO / "deploy/oci/entrypoint.sh", "entrypoint.sh"),
                (REPO / "LICENSE", "LICENSE"),
                (REPO / "crates/hodei-boards/assets/web/NOTICE.md", "NOTICE-web.md"),
                (REPO / "crates/hodei-boards/assets/web/Geist-OFL.txt", "Geist-OFL.txt"),
            ):
                shutil.copy2(src, stage / name)
            self.local_tag = f"localhost/hodei-boards:hdb299-{rev12}"
            rc, _out, err = self.run([
                "podman", "build", "-f", str(REPO / "deploy/oci/Dockerfile"),
                "--build-arg", "HODEI_BOARDS_VERSION=0.1.0",
                "--build-arg", f"SOURCE_REVISION={rev12}",
                "--pull=never", "-t", self.local_tag, str(stage),
            ], timeout=900)
            return self.check(
                "oci_build", "AC1", rc == 0,
                f"rc={rc} tag={self.local_tag} err={tail(err)}")
        finally:
            shutil.rmtree(stage, ignore_errors=True)

    def create_cluster(self):
        self.run(["kind", "delete", "cluster", "--name", CLUSTER], timeout=300)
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
            prov_rc, prov_out, _e = self.kubectl(
                "get", "pods", "-n", "local-path-storage",
                "-o", "jsonpath={.items[0].spec.containers[0].image}",
                timeout=120)
            sc_rc, sc_out, _e = self.kubectl(
                "get", "sc", "standard",
                "-o", "jsonpath={.provisioner}", timeout=120)
            node_detail = (
                f"node={tail(nout)}; kindnetd={cni_out.strip() if cni_rc == 0 else '?'}; "
                f"provisioner={prov_out.strip() if prov_rc == 0 else '?'}; "
                f"storageclass-provisioner={sc_out.strip() if sc_rc == 0 else '?'}; "
                f"create-out={tail(out)}"
            )
            self.host["cluster"] = {
                "node": nout.strip(),
                "kindnetdImage": cni_out.strip(),
                "provisionerImage": prov_out.strip(),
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
            "--format", "{{json .NetworkSettings.Networks}}",
        ], timeout=120)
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
            REGISTRY_IMAGE,
        ], timeout=300)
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
            f"unauthenticated-loopback/kind-network-only healthy={healthy} err={tail(err)}")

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

    def _registry_digest(self, repo, tag):
        try:
            conn = http.client.HTTPConnection("127.0.0.1", self.registry_port, timeout=30)
            conn.request("GET", f"/v2/{repo}/manifests/{tag}",
                         headers={"Accept": (
                             "application/vnd.oci.image.manifest.v1+json,"
                             "application/vnd.docker.distribution.manifest.v2+json")})
            resp = conn.getresponse()
            resp.read()
            digest = resp.getheader("Docker-Content-Digest")
            conn.close()
            return digest
        except (OSError, http.client.HTTPException):
            return None

    def push_image(self):
        env_extra = self._registries_conf_env()
        push_ref = f"127.0.0.1:{self.registry_port}/{REGISTRY_REPO}:hdb299"
        sibling_ref = f"{REGISTRY_ALIAS}:5000/{REGISTRY_REPO}:hdb299"
        self.push_refs += [push_ref, sibling_ref]
        self.run(["podman", "tag", self.local_tag, push_ref], timeout=120)
        rc, _out, err = self.run(
            ["podman", "push", "--tls-verify=false", push_ref],
            timeout=900, env_extra=env_extra)
        digest = self._registry_digest(REGISTRY_REPO, "hdb299") if rc == 0 else None
        self.image_manifest_digest = digest
        return self.check(
            "image_push_digest", "AC1", rc == 0 and bool(digest),
            f"rc={rc} pushed={push_ref} pulled-by-node-as="
            f"{REGISTRY_ALIAS}:5000/{REGISTRY_REPO}@sha256:<digest> "
            f"manifest_digest={digest} err={tail(err)}")

    def push_maintenance_image(self):
        rc_exists, _o, _e = self.run(
            ["podman", "image", "exists", MAINT_BASE_IMAGE], timeout=120)
        detail_extra = ""
        if rc_exists != 0:
            rc_pull, _o2, err2 = self.run(
                ["podman", "pull", MAINT_BASE_IMAGE], timeout=900)
            detail_extra = f"pull rc={rc_pull} err={tail(err2)}; "
            if rc_pull != 0:
                return self.check("maintenance_image_push", "AC1", False,
                                  detail_extra + f"base={MAINT_BASE_IMAGE} missing locally")
        env_extra = self._registries_conf_env()
        push_ref = f"127.0.0.1:{self.registry_port}/{MAINT_REPO}:hdb299"
        sibling_ref = f"{REGISTRY_ALIAS}:5000/{MAINT_REPO}:hdb299"
        self.push_refs += [push_ref, sibling_ref]
        self.run(["podman", "tag", MAINT_BASE_IMAGE, push_ref], timeout=120)
        rc, _out, err = self.run(
            ["podman", "push", "--tls-verify=false", push_ref],
            timeout=900, env_extra=env_extra)
        digest = self._registry_digest(MAINT_REPO, "hdb299") if rc == 0 else None
        self.maint_image_digest = digest
        ref = f"{REGISTRY_ALIAS}:5000/{MAINT_REPO}@{digest}" if digest else ""
        # The maintenance image must carry sqlite3 for the Job payload.
        probe_rc, probe_out, probe_err = (self.run([
            "podman", "run", "--rm", MAINT_BASE_IMAGE, "python3", "-c",
            "import sqlite3; print(sqlite3.sqlite_version)",
        ], timeout=180) if rc == 0 else (1, "", "push failed"))
        sqlite_ok = probe_rc == 0 and bool(probe_out.strip())
        return self.check(
            "maintenance_image_push", "AC1", rc == 0 and bool(digest) and sqlite_ok,
            f"{detail_extra}rc={rc} pushed={push_ref} node-ref={ref} "
            f"digest={digest} sqlite3-in-image={sqlite_ok} ({tail(probe_out + probe_err)}) "
            f"err={tail(err)}")

    def maint_image_ref(self):
        return f"{REGISTRY_ALIAS}:5000/{MAINT_REPO}@{self.maint_image_digest}"

    # -- application under the chart -------------------------------------

    def helm(self, *args, timeout=600):
        return self.run(["helm", *args], timeout=timeout)

    def app_pod_name(self, record=False):
        rc, out, _e = self.kubectl(
            "get", "pods", "-n", APP_NS, "-l",
            "app.kubernetes.io/name=hodei-boards,"
            "app.kubernetes.io/instance=boards",
            "-o", "jsonpath={.items[0].metadata.name}", timeout=120, record=record)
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
            pvc = vol.get("persistentVolumeClaim") or {}
            if vol.get("name") == "data":
                claim = pvc.get("claimName")
        return claim, dep["spec"].get("replicas")

    def install_app(self):
        self.kubectl("create", "ns", APP_NS, timeout=120)
        self.kubectl(
            "label", "ns", APP_NS,
            "pod-security.kubernetes.io/enforce=restricted",
            "pod-security.kubernetes.io/audit=restricted",
            "pod-security.kubernetes.io/warn=restricted", timeout=120)
        argv = ["install", RELEASE, str(REPO / "deploy/helm/hodei-boards"),
                "-n", APP_NS,
                "--set", f"image.repository={REGISTRY_ALIAS}:5000/{REGISTRY_REPO}",
                "--set-string", f"image.digest={self.image_manifest_digest}",
                "--set", "bootstrap=true"]
        rc, out, err = self.helm(*argv, timeout=600)
        if rc != 0:
            return self.check("app_install_ready", "AC1", False,
                              f"helm install rc={rc} out={tail(out)} err={tail(err)}")
        rc2, out2, err2 = self.kubectl(
            "rollout", "status", f"deployment/{FULLNAME}", "-n", APP_NS,
            "--timeout=600s", timeout=700)
        ready = rc2 == 0
        pvc = ""
        if ready:
            _r, vout, _e = self.kubectl(
                "get", "pvc", ORIG_CLAIM, "-n", APP_NS,
                "-o", "jsonpath={.status.phase} modes={.spec.accessModes} "
                "volume={.spec.volumeName} sc={.spec.storageClassName}",
                timeout=120)
            pvc = vout.strip()
            for chunk in pvc.split():
                if chunk.startswith("volume="):
                    self.orig_volume = chunk.split("=", 1)[1]
        return self.check(
            "app_install_ready", "AC1", ready,
            f"helm install private profile into restricted ns {APP_NS} rc={rc}; "
            f"rollout rc={rc2} out={tail(out2)} err={tail(err2)}; pvc={pvc}")

    # -- port-forward tunnel ----------------------------------------------

    def http_tunnel(self, method, path, body=None, timeout=30):
        conn = http.client.HTTPConnection("localhost", self.tunnel_port, timeout=timeout)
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
        deadline = time.time() + timeout_s
        while time.time() < deadline:
            try:
                status, body = self.http_tunnel("GET", "/readyz", timeout=5)
                self.tunnel_diag_text += f" last=/readyz {status} {tail(body, 120)}"
                if status == 200:
                    return True
            except (OSError, http.client.HTTPException) as exc:
                self.tunnel_diag_text += f" last-error={exc!r}"
            if self.tunnel_proc.poll() is not None:
                self.tunnel_diag_text += (
                    f" port-forward exited rc={self.tunnel_proc.poll()}")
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

    # -- seed and snapshot --------------------------------------------------

    def seed_writes(self):
        if not self.tunnel_up():
            return self.check("seed_writes_confirmed", "AC1", False,
                              "port-forward did not reach /readyz 200; " + self.tunnel_diag())
        confirmed = []
        details = []
        ok = True
        try:
            status, body = self.http_tunnel("GET", "/healthz")
            ok = ok and status == 200
            details.append(f"GET /healthz={status}")
            status, body = self.http_tunnel("POST", "/api/tasks", {
                "title": TASK_TITLE,
                "description": "Creada en el ensayo HDB-299 antes del respaldo",
                "acceptanceCriteriaItems": [{"text": CRITERION_TEXT, "checked": False}],
            })
            created = status in (200, 201)
            self.task_id = find_task_id(json.loads(body)) if created else None
            ok = ok and created and bool(self.task_id)
            confirmed.append({"op": "create_task_1", "id": self.task_id,
                              "at": iso(time.time()), "status": status})
            details.append(f"POST /api/tasks={status} id={self.task_id}")
            status, body = self.http_tunnel(
                "POST", f"/api/tasks/{self.task_id}/evidence", {
                    "criterionIndex": 1,
                    "result": "pass",
                    "producer": EVIDENCE_PRODUCER,
                    "method": "ensayo kind HDB-299 con respaldo cifrado",
                    "note": "Evidencia registrada antes del respaldo",
                    "codeRevision": (self.source_sha or "")[:12],
                })
            ok = ok and status == 200
            confirmed.append({"op": "evidence_add", "id": self.task_id,
                              "at": iso(time.time()), "status": status})
            details.append(f"POST evidence={status} body={tail(body, 160)}")
            status, body = self.http_tunnel(
                "POST", f"/api/tasks/{self.task_id}/claim",
                {"actor": CLAIM_ACTOR, "leaseTtlSeconds": 3600})
            claim_ok = status == 200
            self.claim_response = json.loads(body) if claim_ok else None
            ok = ok and claim_ok
            confirmed.append({"op": "claim", "id": self.task_id,
                              "at": iso(time.time()), "status": status})
            details.append(f"POST claim={status} body={tail(body, 220)}")
            status, body = self.http_tunnel("POST", "/api/tasks", {
                "title": TASK2_TITLE,
                "description": "Segunda escritura confirmada antes del respaldo",
            })
            created2 = status in (200, 201)
            self.task2_id = find_task_id(json.loads(body)) if created2 else None
            ok = ok and created2 and bool(self.task2_id)
            confirmed.append({"op": "create_task_2", "id": self.task2_id,
                              "at": iso(time.time()), "status": status})
            details.append(f"POST /api/tasks#2={status} id={self.task2_id}")
            # Pre-backup snapshot for reconciliation.
            snap = {}
            for key, path in (
                ("task1", f"/api/tasks/{self.task_id}"),
                ("task2", f"/api/tasks/{self.task2_id}"),
                ("evidence", f"/api/tasks/{self.task_id}/evidence"),
                ("eligibility", f"/api/tasks/{self.task_id}/eligibility"),
            ):
                st, bd = self.http_tunnel("GET", path)
                ok = ok and st == 200
                snap[key] = json.loads(bd) if st == 200 else None
                details.append(f"GET {key}={st}")
            snap["claim"] = self.claim_response
            self.snapshot = snap
            self.timings["lastConfirmedWriteAt"] = time.time()
            self.host["confirmedWrites"] = confirmed
        except (OSError, http.client.HTTPException, json.JSONDecodeError) as exc:
            ok = False
            details.append(f"exception={exc!r}")
        finally:
            self.tunnel_down()
        # Journal seed: the reference execution demo issues real
        # journal operations + audit rows + receipts through the
        # local store (verified locally: operations/audit/receipts
        # become non-empty) without touching task status. It runs
        # as the in-pod CLI against the same volume the server serves.
        if ok and self.task_id:
            pod = self.app_pod_name()
            demo_cmd = (
                "cd /var/lib/hodei-boards && hodei-boards task execution demo "
                f"{self.task_id} --criterion 1 --actor hdb299-exercise"
            )
            rc_demo, out_demo, err_demo = self.kubectl(
                "exec", f"pod/{pod}", "-n", APP_NS, "--",
                "sh", "-c", demo_cmd, timeout=300)
            demo_ok = rc_demo == 0 and '"ok": true' in out_demo
            ok = ok and demo_ok
            confirmed.append({"op": "execution_demo_journal_seed",
                              "id": self.task_id, "at": iso(time.time()),
                              "status": rc_demo})
            self.timings["lastConfirmedWriteAt"] = time.time()
            self.host["confirmedWrites"] = confirmed
            details.append(
                f"exec demo rc={rc_demo} ok-json={demo_ok} out={tail(out_demo, 200)} "
                f"err={tail(err_demo, 200)}")
        return self.check("seed_writes_confirmed", "AC1", ok, "; ".join(details))

    # -- stop writer ---------------------------------------------------------

    def stop_writer(self):
        self.timings["writerStopStartedAt"] = time.time()
        rc, out, err = self.kubectl(
            "scale", f"deployment/{FULLNAME}", "-n", APP_NS, "--replicas=0",
            timeout=300)
        gone = False
        deadline = time.time() + 240
        while time.time() < deadline and not gone:
            pod = self.app_pod_name()
            _claim, replicas = self.deployment_claim()
            gone = (pod == "" and replicas == 0)
            if not gone:
                time.sleep(3)
        self.timings["writerStoppedAt"] = time.time()
        ok = rc == 0 and gone
        return self.check(
            "writer_stopped_verified", "AC1", ok,
            f"scale rc={rc} err={tail(err)}; app_pod={self.app_pod_name()!r}; "
            f"replicas={self.deployment_claim()[1]}; "
            f"stop-duration={self.timings['writerStoppedAt'] - self.timings['writerStopStartedAt']:.1f}s")

    def write_during_stop(self):
        attempted_at = time.time()
        accepted = False
        detail = ""
        up = self.tunnel_up(timeout_s=25)
        if up:
            try:
                status, body = self.http_tunnel("POST", "/api/tasks", {
                    "title": "HDB-299 escritura durante la parada (debe fallar)",
                })
                accepted = status in (200, 201) and bool(find_task_id(json.loads(body)))
                detail = f"tunnel up but POST /api/tasks={status} accepted={accepted} body={tail(body, 160)}"
            except (OSError, http.client.HTTPException, json.JSONDecodeError) as exc:
                detail = f"tunnel up, POST raised {exc!r} (not accepted)"
        else:
            detail = "port-forward never reached /readyz (no service during stop); " + tail(self.tunnel_diag(), 300)
        self.tunnel_down()
        self.host["writeDuringStop"] = {
            "attemptedAt": iso(attempted_at), "accepted": accepted, "detail": detail,
        }
        return self.check(
            "write_during_stop_rejected", "AC1", not accepted,
            f"attemptedAt={iso(attempted_at)} accepted={accepted}; {detail}")

    # -- maintenance Job plumbing ---------------------------------------------

    def ensure_scripts_configmap(self):
        self.kubectl("delete", "configmap", "hdb299-volume-job-scripts",
                     "-n", APP_NS, "--ignore-not-found=true", timeout=120)
        rc, _out, err = self.kubectl(
            "create", "configmap", "hdb299-volume-job-scripts", "-n", APP_NS,
            f"--from-file=volume_job.py={JOB_DIR / 'volume_job.py'}", timeout=120)
        return rc == 0, f"rc={rc} err={tail(err)}"

    def render_and_apply_job(self, name, claim, read_only, args_list, expected_sha=""):
        template = (JOB_DIR / "volume-jobs.yaml").read_text(encoding="utf-8")
        rendered = (
            template.replace("__JOB_NAME__", name)
            .replace("__IMAGE__", self.maint_image_ref())
            .replace("__ARGS_JSON__", json.dumps(args_list))
            .replace("__CLAIM__", claim)
            .replace("__DATA_READ_ONLY__", "true" if read_only else "false")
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
            "-o", "jsonpath={.items[0].metadata.name}", timeout=120, record=record)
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
                "logs", f"pod/{pod}", "-n", APP_NS, timeout=120, record=False)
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
            "describe", "pod", pod, "-n", APP_NS, timeout=120, record=False)
        return (f"phase={phase} exitCode={code} "
                f"describe-tail={tail(dout, 600)}")

    def exec_cat(self, pod, path):
        code = (
            "import sys;"
            f"sys.stdout.buffer.write(open({path!r},'rb').read())"
        )
        rc, out, err = self.run_bytes(
            ["kubectl", "--context", CONTEXT, "exec", f"pod/{pod}",
             "-n", APP_NS, "--", "python3", "-c", code], timeout=300)
        return rc, out, err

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
        return rc, tail(err.decode(errors="replace") if isinstance(err, bytes) else err)

    def wait_job_done(self, job_name, pod, timeout_s=300):
        """Return exit code once the pod terminates, or None on timeout."""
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
        """Mount claim read-only in an inspect Job; return parsed inspect.json."""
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
            return None, f"no INSPECT_READY (pod={pod} phase={phase}); logs={tail(logs, 400)}; {diag}"
        rc, out, err = self.exec_cat(pod, "/scratch/inspect.json")
        touch_ok, touch_err = self.exec_touch(pod, "/scratch/.release")
        code = self.wait_job_done(job_name, pod)
        self.delete_job(job_name)
        if rc != 0 or not touch_ok or code != 0:
            return None, f"exec rc={rc} touch={touch_ok}({touch_err}) exit={code} err={tail(err.decode(errors='replace') if isinstance(err, bytes) else err)}"
        try:
            return json.loads(out.decode("utf-8")), ""
        except (json.JSONDecodeError, UnicodeDecodeError) as exc:
            return None, f"inspect.json parse: {exc!r}"

    def make_pvc(self, claim):
        manifest = {
            "apiVersion": "v1",
            "kind": "PersistentVolumeClaim",
            "metadata": {"name": claim},
            "spec": {
                "accessModes": ["ReadWriteOncePod"],
                "storageClassName": "standard",
                "resources": {"requests": {"storage": "1Gi"}},
            },
        }
        rc, _out, err = self.apply_manifest(manifest, namespace=APP_NS)
        if rc != 0:
            return False, f"apply rc={rc} err={tail(err)}"
        # StorageClass standard in kind binds WaitForFirstConsumer:
        # the claim stays Pending until a consuming pod is scheduled
        # (proven live: "waiting for first consumer to be created
        # before binding"). Binding is therefore verified through
        # the Job pods that mount the claim, not by polling here.
        return True, "applied; binds on first consumer (WaitForFirstConsumer)"

    # -- backup ---------------------------------------------------------------

    def backup_phase(self):
        ok_cm, cm_detail = self.ensure_scripts_configmap()
        if not ok_cm:
            return self.check("backup_job_complete", "AC1", False,
                              f"configmap: {cm_detail}")
        ok_apply, detail = self.render_and_apply_job(
            "hdb299-backup", ORIG_CLAIM, True,
            ["--mode", "backup", "--src", "/data", "--scratch", "/scratch"])
        if not ok_apply:
            return self.check("backup_job_complete", "AC1", False,
                              f"apply failed: {detail}")
        pod, phase = self.wait_job_pod_running("hdb299-backup")
        if not pod:
            self.delete_job("hdb299-backup")
            return self.check("backup_job_complete", "AC1", False,
                              f"no job pod (phase={phase})")
        line, logs = self.wait_log_line(pod, "BACKUP_READY")
        if line is None:
            diag = self.pod_diagnostics(pod)
            self.delete_job("hdb299-backup")
            return self.check("backup_job_complete", "AC1", False,
                              f"no BACKUP_READY from pod {pod}; logs={tail(logs, 500)}; {diag}")
        match = re.search(r"sha256=([0-9a-f]{64})", line)
        announced = match.group(1) if match else None
        rc, tar_out, tar_err = self.exec_cat(pod, "/scratch/backup.tar.gz")
        rc_sum, sum_out, _e = self.exec_cat(pod, "/scratch/backup-summary.json")
        touch_ok, touch_err = (False, "skipped")
        code = None
        if rc == 0:
            touch_ok, touch_err = self.exec_touch(pod, "/scratch/.release")
            if touch_ok:
                code = self.wait_job_done("hdb299-backup", pod)
        self.delete_job("hdb299-backup")
        extracted_sha = sha256_bytes(tar_out) if rc == 0 else None
        summary = {}
        if rc_sum == 0:
            try:
                summary = json.loads(sum_out.decode("utf-8"))
            except (json.JSONDecodeError, UnicodeDecodeError):
                summary = {}
        ok = (
            rc == 0 and bool(tar_out) and announced is not None
            and extracted_sha == announced
            and summary.get("tarSha256") in (None, announced)
            and touch_ok and code == 0
        )
        if ok:
            self.tar_sha = announced
            self.tar_bytes = tar_out
            written = self.work / "backup.tar.gz"
            written.write_bytes(tar_out)
            self.host["backup"] = {
                "tarSha256": announced,
                "tarBytes": len(tar_out),
                "manifestFiles": summary.get("manifestFiles"),
                "jobPod": pod,
            }
            self.timings["backupTarExtractedAt"] = time.time()
        err_text = tar_err.decode(errors="replace") if isinstance(tar_err, bytes) else tar_err
        return self.check(
            "backup_job_complete", "AC1", ok,
            f"pod={pod} BACKUP_READY sha256={announced}; extracted-bytes={len(tar_out)} "
            f"extracted-sha256={extracted_sha} match={extracted_sha == announced}; "
            f"summary={summary}; release-touch={touch_ok}({touch_err}) job-exit={code} "
            f"exec-rc={rc} err={tail(err_text)}")

    def host_verify_and_encrypt(self):
        from cryptography.exceptions import InvalidTag
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM

        staging = self.work / "staging-pre"
        staging.mkdir(parents=True, exist_ok=True)
        try:
            with tarfile.open(fileobj=io.BytesIO(self.tar_bytes), mode="r:gz") as tar:
                tar.extractall(staging, filter="data")
            manifest = VOLUME_JOB.verify_manifest(staging)
            db_path = staging / VOLUME_JOB.DB_REL
            integrity = VOLUME_JOB.sqlite_integrity(db_path) if db_path.is_file() else "missing"
            self.dump_pre = VOLUME_JOB.dump_journal(db_path) if db_path.is_file() else None
        except Exception as exc:  # malformed tar/manifest: fail closed
            return self.check("backup_encrypted_hostside", "AC1", False,
                              f"host manifest validation failed: {exc!r}")
        tasks = sorted((staging / "backlog" / "tasks").glob("task-*.md"))
        task1 = next((p for p in tasks if p.name.lower().startswith("task-1")), None)
        evidence_file = staging / "backlog" / ".evidence" / f"{self.task_id}.json" \
            if self.task_id else None
        self.staging_pre = staging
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
        audit = (self.dump_pre or {}).get("audit_outbox") or {}
        ok = (
            integrity == "ok" and roundtrip_ok and task1 is not None
            and bool(self.evidence_rel) and ops.get("count", 0) > 0
        )
        self.host["encryption"] = {
            "mechanism": "AES-256-GCM host-side (python cryptography AESGCM) "
                         "after host manifest verification; ephemeral 32-byte "
                         "key generated in the exercise host process, never "
                         "sent to the cluster; nonce 12 bytes prepended; "
                         "AAD=b'hdb299-backup-v1'",
            "inJobEncryption": "NOT_RUN: python:3.12-slim carries no cryptography "
                               "module and openssl enc has no AEAD; tar crossed "
                               "to the host in clear over local kubectl exec",
            "keySha256Fingerprint": self.key_fingerprint,
            "ciphertextSha256": self.enc_sha,
            "ciphertextBytes": len(self.enc_bytes),
            "plaintextTarSha256": self.tar_sha,
            "plaintextTarBytes": len(self.tar_bytes),
        }
        return self.check(
            "backup_encrypted_hostside", "AC1", ok,
            f"manifest-files={len(manifest['files'])} sqlite-integrity={integrity} "
            f"task1={self.task1_rel} sha={self.task1_staged_sha} "
            f"evidence={self.evidence_rel} sha={self.evidence_staged_sha} "
            f"journal-ops={ops.get('count')} maxSeq={ops.get('maxSeq')} "
            f"audit={audit.get('count')} maxSeq={audit.get('maxSeq')}; "
            f"AES-256-GCM ciphertext-sha256={self.enc_sha} bytes={len(self.enc_bytes)} "
            f"key-fingerprint-sha256={self.key_fingerprint} roundtrip={roundtrip_ok}")

    def decrypt_backup(self, enc_bytes):
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM
        return AESGCM(self.key).decrypt(enc_bytes[:12], enc_bytes[12:], GCM_AAD)

    def deploy_unchanged(self):
        claim, replicas = self.deployment_claim()
        return claim, replicas

    # -- negatives (AC2) --------------------------------------------------------

    def negative_corrupt_ciphertext(self):
        from cryptography.exceptions import InvalidTag

        ok_pvc, pvc_detail = self.make_pvc(NEG1_CLAIM)
        if not ok_pvc:
            return self.check("negative_corrupt_ciphertext_rejected", "AC2", False,
                              f"neg1 PVC: {pvc_detail}")
        corrupted = bytearray(self.enc_bytes)
        corrupted[len(corrupted) // 2] ^= 0xFF
        rejected = False
        error = ""
        try:
            self.decrypt_backup(bytes(corrupted))
        except InvalidTag as exc:
            rejected = True
            error = repr(exc)
        except Exception as exc:
            error = f"unexpected {exc!r}"
        inspected, insp_err = self.run_inspect(NEG1_CLAIM, "hdb299-inspect-neg1")
        empty = inspected is not None and inspected.get("files") == []
        claim, replicas = self.deploy_unchanged()
        untouched = claim == ORIG_CLAIM and replicas == 0
        self.host["negativeCorruptCiphertext"] = {
            "gcmRejected": rejected, "error": error,
            "destinationClaim": NEG1_CLAIM, "destinationFiles": (
                inspected or {}).get("files"),
            "deploymentClaim": claim, "deploymentReplicas": replicas,
        }
        return self.check(
            "negative_corrupt_ciphertext_rejected", "AC2",
            rejected and empty and untouched,
            f"flipped byte at {len(corrupted) // 2} of {len(corrupted)}-byte ciphertext; "
            f"host GCM InvalidTag rejected={rejected} ({error}); "
            f"destination {NEG1_CLAIM} files={(inspected or {}).get('files')} "
            f"inspect-err={insp_err!r}; deployment claim={claim} replicas={replicas} "
            f"(never reopened on unverified target)")

    def _run_restore_job_expect(self, job_name, claim, tar_bytes, expected_sha):
        """Stream tar into a restore Job; return (exit_code, logs)."""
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
        code = self.wait_job_done(job_name, pod) if (stream_rc == 0 and touch_ok) else None
        _rc, logs, _e = self.kubectl("logs", f"pod/{pod}", "-n", APP_NS,
                                     timeout=120, record=False)
        self.delete_job(job_name)
        return code, (f"pod={pod} stream-rc={stream_rc}({stream_err}) "
                      f"touch={touch_ok}({touch_err}) exit={code} logs={tail(logs, 400)}")

    def negative_corrupt_tar(self):
        corrupted = bytearray(self.tar_bytes)
        corrupted[len(corrupted) // 2] ^= 0xFF
        code, detail = self._run_restore_job_expect(
            "hdb299-restore-neg", NEG1_CLAIM, bytes(corrupted), self.tar_sha)
        rejected = code == 1 and "sha256-mismatch" in detail
        inspected, insp_err = self.run_inspect(NEG1_CLAIM, "hdb299-inspect-neg1b")
        empty = inspected is not None and inspected.get("files") == []
        claim, replicas = self.deploy_unchanged()
        untouched = claim == ORIG_CLAIM and replicas == 0
        return self.check(
            "negative_corrupt_tar_rejected_in_job", "AC2",
            rejected and empty and untouched,
            f"byte flipped in plaintext tar streamed to restore Job on {NEG1_CLAIM}; "
            f"job exit={code} sha256-mismatch={rejected}; destination files="
            f"{(inspected or {}).get('files')} inspect-err={insp_err!r}; "
            f"deployment claim={claim} replicas={replicas}; {detail}")

    def negative_occupied(self):
        ok_pvc, pvc_detail = self.make_pvc(NEG2_CLAIM)
        if not ok_pvc:
            return self.check("negative_occupied_rejected", "AC2", False,
                              f"neg2 PVC: {pvc_detail}")
        sentinel_sha = sha256_bytes(b"hdb299-occupied-sentinel\n")
        ok_apply, detail = self.render_and_apply_job(
            "hdb299-seed-sentinel", NEG2_CLAIM, False,
            ["--mode", "seed-sentinel", "--dst", "/data"])
        if not ok_apply:
            return self.check("negative_occupied_rejected", "AC2", False,
                              f"sentinel apply: {detail}")
        pod, _phase = self.wait_job_pod_running("hdb299-seed-sentinel")
        seed_code = self.wait_job_done("hdb299-seed-sentinel", pod) if pod else None
        self.delete_job("hdb299-seed-sentinel")
        code, detail2 = self._run_restore_job_expect(
            "hdb299-restore-occ", NEG2_CLAIM, self.tar_bytes, self.tar_sha)
        rejected = code == 1 and "destination-occupied" in detail2
        inspected, insp_err = self.run_inspect(NEG2_CLAIM, "hdb299-inspect-neg2")
        files = (inspected or {}).get("files") or []
        sentinel_intact = (
            len(files) == 1 and files[0].get("path") == "SENTINEL.txt"
            and files[0].get("sha256") == sentinel_sha
        )
        claim, replicas = self.deploy_unchanged()
        untouched = claim == ORIG_CLAIM and replicas == 0
        self.host["negativeOccupied"] = {
            "sentinelSha256": sentinel_sha, "destinationFiles": files,
            "deploymentClaim": claim, "deploymentReplicas": replicas,
        }
        return self.check(
            "negative_occupied_rejected", "AC2",
            seed_code == 0 and rejected and sentinel_intact and untouched,
            f"sentinel seeded on {NEG2_CLAIM} (exit={seed_code}); good tar offered; "
            f"restore exit={code} destination-occupied logged={rejected}; "
            f"destination after={files} sentinel-sha-match={sentinel_intact} "
            f"inspect-err={insp_err!r}; deployment claim={claim} replicas={replicas}; "
            f"{detail2}")

    # -- positive restore ---------------------------------------------------------

    def positive_restore(self):
        ok_pvc, pvc_detail = self.make_pvc(RESTORED_CLAIM)
        if not ok_pvc:
            return self.check("restore_job_complete", "AC1", False,
                              f"restored PVC: {pvc_detail}")
        # Host gate before anything enters the cluster.
        try:
            plain = self.decrypt_backup(self.enc_bytes)
            host_ok = sha256_bytes(plain) == self.tar_sha
        except Exception as exc:
            return self.check("restore_job_complete", "AC1", False,
                              f"host decrypt failed: {exc!r}")
        code_str, dest_detail = self._run_restore_job_expect(
            "hdb299-restore", RESTORED_CLAIM, plain, self.tar_sha)
        restored_ok = code_str == 0 and "RESTORE_OK" in dest_detail and host_ok
        if not self.check(
                "restore_job_complete", "AC1", restored_ok,
                f"new PVC {RESTORED_CLAIM} ({pvc_detail}); host decrypt sha-match="
                f"{host_ok}; job exit={code_str}; {dest_detail}"):
            return False
        inspected, insp_err = self.run_inspect(
            RESTORED_CLAIM, "hdb299-inspect-restored")
        if inspected is None:
            return self.check("restored_files_match", "AC1", False,
                              f"inspect failed: {insp_err}")
        files = {f["path"]: f["sha256"] for f in inspected.get("files") or []}
        task_ok = files.get(self.task1_rel) == self.task1_staged_sha
        evidence_ok = files.get(self.evidence_rel) == self.evidence_staged_sha
        no_sidecars = not any(p.endswith(("-wal", "-shm")) for p in files)
        no_mutex = not any(p.endswith(".mutex") or ".mutex/" in p for p in files)
        self.check(
            "restored_files_match", "AC1", task_ok and evidence_ok and no_sidecars and no_mutex,
            f"inspect files={len(files)}; task1 {self.task1_rel} sha-match={task_ok}; "
            f"evidence {self.evidence_rel} sha-match={evidence_ok}; "
            f"sidecars-absent={no_sidecars} mutex-absent={no_mutex}")
        journal = inspected.get("journal") or {}
        pre = self.dump_pre or {}
        journal_ok = (
            journal.get("integrity_check") == "ok"
            and (journal.get("operations") or {}).get("sha256")
            == (pre.get("operations") or {}).get("sha256")
            and (journal.get("operations") or {}).get("count")
            == (pre.get("operations") or {}).get("count")
            and (journal.get("audit_outbox") or {}).get("sha256")
            == (pre.get("audit_outbox") or {}).get("sha256")
            and (journal.get("operational_receipts") or {}).get("sha256")
            == (pre.get("operational_receipts") or {}).get("sha256")
        )
        self.timings["restoreJobsDoneAt"] = time.time()
        return self.check(
            "restored_journal_matches", "AC1", journal_ok,
            f"integrity={journal.get('integrity_check')}; "
            f"operations count={(journal.get('operations') or {}).get('count')} "
            f"maxSeq={(journal.get('operations') or {}).get('maxSeq')} "
            f"digest-match={bool(journal_ok)}; "
            f"audit count={(journal.get('audit_outbox') or {}).get('count')} "
            f"maxSeq={(journal.get('audit_outbox') or {}).get('maxSeq')}; "
            f"receipts count={(journal.get('operational_receipts') or {}).get('count')}; "
            f"writer_leases(restored)={journal.get('writer_leases')} "
            f"writer_leases(backup)={pre.get('writer_leases')}")

    def deploy_restored_and_reconcile(self):
        argv = ["upgrade", RELEASE, str(REPO / "deploy/helm/hodei-boards"),
                "-n", APP_NS,
                "--set", f"image.repository={REGISTRY_ALIAS}:5000/{REGISTRY_REPO}",
                "--set-string", f"image.digest={self.image_manifest_digest}",
                "--set", "bootstrap=false",
                "--set", f"persistence.existingClaim={RESTORED_CLAIM}",
                "--set", "resources.limits.memory=768Mi"]
        rc, out, err = self.helm(*argv, timeout=600)
        if rc != 0:
            return self.check("service_reconciles_before_writes", "AC1", False,
                              f"helm upgrade rc={rc} out={tail(out)} err={tail(err)}")
        rc2, out2, err2 = self.kubectl(
            "rollout", "status", f"deployment/{FULLNAME}", "-n", APP_NS,
            "--timeout=600s", timeout=700)
        claim, replicas = self.deployment_claim()
        if rc2 != 0 or claim != RESTORED_CLAIM:
            return self.check(
                "service_reconciles_before_writes", "AC1", False,
                f"rollout rc={rc2} out={tail(out2)} err={tail(err2)}; "
                f"deployment claim={claim} replicas={replicas}")
        if not self.tunnel_up():
            return self.check("service_reconciles_before_writes", "AC1", False,
                              "port-forward did not reach /readyz on restored volume; "
                              + self.tunnel_diag())
        mismatches = []
        details = []
        ok = True
        try:
            pre1 = (self.snapshot.get("task1") or {})
            status, body = self.http_tunnel("GET", f"/api/tasks/{self.task_id}")
            post1 = json.loads(body) if status == 200 else {}
            ok = ok and status == 200
            for key in ("id", "title", "description", "status",
                        "acceptanceCriteriaItems", "definitionOfDoneItems",
                        "labels", "assignee"):
                if key in pre1 and pre1.get(key) != post1.get(key):
                    mismatches.append(
                        f"{key}: pre={pre1.get(key)!r} post={post1.get(key)!r}")
            details.append(f"GET task1={status} field-mismatches={mismatches}")
            crit_pre = [i.get("text") for i in (pre1.get("acceptanceCriteriaItems") or [])]
            crit_post = [i.get("text") for i in (post1.get("acceptanceCriteriaItems") or [])]
            details.append(f"criteria pre={crit_pre} post={crit_post}")
            status, body = self.http_tunnel(
                "GET", f"/api/tasks/{self.task_id}/evidence")
            evidence_ok = (
                status == 200 and EVIDENCE_PRODUCER in body
                and CRITERION_TEXT in body and '"pass"' in body
            )
            ok = ok and evidence_ok
            details.append(f"GET evidence={status} producer+pass+criterion={evidence_ok} "
                           f"body={tail(body, 300)}")
            status, body = self.http_tunnel(
                "GET", f"/api/tasks/{self.task_id}/eligibility")
            elig = json.loads(body) if status == 200 else {}
            seeded = self.claim_response or {}
            claim_ok = (
                status == 200
                and elig.get("claimHolderSubject") == seeded.get("holderSubject")
                and elig.get("claimGeneration") == seeded.get("generation")
                and bool(elig.get("claimHolderSubject"))
            )
            ok = ok and claim_ok
            details.append(
                f"GET eligibility={status} holder={elig.get('claimHolderSubject')!r} "
                f"(seeded {seeded.get('holderSubject')!r}) generation="
                f"{elig.get('claimGeneration')} (seeded {seeded.get('generation')}) "
                f"claimState={elig.get('claimState')} match={claim_ok}")
            status, body = self.http_tunnel("GET", f"/api/tasks/{self.task2_id}")
            task2_ok = status == 200 and TASK2_TITLE in body
            ok = ok and task2_ok
            details.append(f"GET task2={status} title-present={task2_ok}")
        except (OSError, http.client.HTTPException, json.JSONDecodeError) as exc:
            ok = False
            details.append(f"exception={exc!r} {self.tunnel_diag()}")
        finally:
            self.tunnel_down()
        verified = ok and not mismatches
        if verified:
            self.timings["serviceVerifiedOnRestoredAt"] = time.time()
        return self.check(
            "service_reconciles_before_writes", "AC1", verified,
            f"helm upgrade existingClaim={RESTORED_CLAIM} bootstrap=false rc={rc}; "
            f"rollout rc={rc2}; deployment claim={claim}; " + "; ".join(details))

    def write_after_verify(self):
        if not self.tunnel_up():
            return self.check("write_accepted_after_verify", "AC1", False,
                              "port-forward down; " + self.tunnel_diag())
        details = []
        ok = True
        new_id = None
        try:
            status, body = self.http_tunnel("POST", "/api/tasks", {
                "title": TASK3_TITLE,
                "description": "Creada tras la restauracion verificada (HDB-299)",
            })
            new_id = find_task_id(json.loads(body)) if status in (200, 201) else None
            ok = ok and status in (200, 201) and bool(new_id)
            details.append(f"POST /api/tasks={status} id={new_id}")
            if new_id:
                status, body = self.http_tunnel("GET", f"/api/tasks/{new_id}")
                ok = ok and status == 200 and TASK3_TITLE in body
                details.append(f"GET new task={status} title-present={TASK3_TITLE in body}")
        except (OSError, http.client.HTTPException, json.JSONDecodeError) as exc:
            ok = False
            details.append(f"exception={exc!r}")
        finally:
            self.tunnel_down()
        self.host["postRestoreWrite"] = {"id": new_id, "accepted": ok}
        return self.check("write_accepted_after_verify", "AC1", ok, "; ".join(details))

    def original_intact(self):
        inspected, insp_err = self.run_inspect(ORIG_CLAIM, "hdb299-inspect-original")
        if inspected is None:
            return self.check("original_volume_intact", "AC2", False,
                              f"inspect failed: {insp_err}")
        files = {f["path"]: f["sha256"] for f in inspected.get("files") or []}
        task_ok = files.get(self.task1_rel) == self.task1_staged_sha
        journal = inspected.get("journal") or {}
        pre = self.dump_pre or {}
        journal_ok = (
            (journal.get("operations") or {}).get("sha256")
            == (pre.get("operations") or {}).get("sha256")
            and (journal.get("audit_outbox") or {}).get("sha256")
            == (pre.get("audit_outbox") or {}).get("sha256")
        )
        return self.check(
            "original_volume_intact", "AC2", task_ok and journal_ok,
            f"original claim {ORIG_CLAIM} after negatives+restore: "
            f"task1 sha-match={task_ok} journal-digest-match={journal_ok} "
            f"files={len(files)} err={insp_err!r}")

    # -- cleanup and receipt -----------------------------------------------------

    def cleanup(self):
        self.tunnel_down()
        detail = ""
        if self.cluster_created:
            rc, _o, err = self.run(
                ["kind", "delete", "cluster", "--name", CLUSTER,
                 "--kubeconfig", str(self.kubeconfig)], timeout=600)
            detail += f"kind delete rc={rc} err={tail(err)}; "
        rc, out, err = self.run(["kind", "get", "clusters"], timeout=120)
        cluster_gone = CLUSTER not in (out or "").split()
        detail += f"kind get clusters contains {CLUSTER}: {not cluster_gone} ({tail(out)})"
        self.check("cleanup_cluster_deleted", "AC1", cluster_gone, detail)
        self.cluster_created = False

        reg_rc, _o, _e = self.run(
            ["podman", "rm", "-f", REGISTRY_CONTAINER], timeout=300)
        rc, out, _e = self.run([
            "podman", "ps", "-a", "--format", "{{.Names}}",
            "--filter", f"name={REGISTRY_CONTAINER}",
        ], timeout=120)
        registry_gone = REGISTRY_CONTAINER not in (out or "")
        self.check(
            "cleanup_registry_stopped", "AC1", registry_gone,
            f"podman rm -f rc={reg_rc}; ps-filter still lists it: {not registry_gone}")
        self.registry_started = False

        img_detail = []
        for ref in [self.local_tag, *self.push_refs]:
            if ref:
                rc, _o, err = self.run(["podman", "rmi", "-f", ref], timeout=300)
                img_detail.append(f"rmi {ref} rc={rc}")
        rc, out, _e = self.run([
            "podman", "images", "--format", "{{.Repository}}:{{.Tag}}",
        ], timeout=120)
        leftover = [line for line in (out or "").splitlines() if "hdb299" in line]
        self.check("cleanup_local_images", "AC1", not leftover,
                   "; ".join(img_detail) + f"; leftover-hdb299-tags={leftover}")

        rc, out, _e = self.run([
            "podman", "ps", "-a", "--format", "{{.Names}}",
            "--filter", "name=hdb299",
        ], timeout=120)
        ours_gone = "hdb299" not in (out or "")
        rc_net, out_net, _e = self.run(["podman", "network", "inspect", "kind"],
                                       timeout=120)
        count = None
        if rc_net == 0:
            try:
                data = json.loads(out_net)
                entry = data[0] if isinstance(data, list) else data
                count = len(entry.get("containers") or {})
            except (json.JSONDecodeError, TypeError, IndexError):
                count = None
        self.check(
            "cleanup_kind_network", "AC1", ours_gone,
            f"podman ps name=hdb299 empty={ours_gone}; kind network inspect rc={rc_net}; "
            f"attached containers={count} (shared provider network intentionally "
            f"left in place; other workers' containers are not ours to remove)")

    def measurements(self):
        t_stop = self.timings.get("writerStopStartedAt")
        t_verified = self.timings.get("serviceVerifiedOnRestoredAt")
        rto = None
        if t_stop and t_verified:
            rto = round(t_verified - t_stop, 1)
        confirmed = self.host.get("confirmedWrites") or []
        during = self.host.get("writeDuringStop") or {}
        return {
            "rtoSeconds": rto,
            "rtoDefinition": "writerStopStartedAt (kubectl scale --replicas=0 "
                             "invocation) to serviceVerifiedOnRestoredAt "
                             "(task/evidence/claim/second-task reconciliation "
                             "passed over the tunnel on the restored PVC, "
                             "before any new write)",
            "rpo": {
                "confirmedWritesBeforeStop": confirmed,
                "confirmedWritesLost": 0 if self._rpo_zero_proven() else None,
                "lastConfirmedWriteAt": iso(self.timings["lastConfirmedWriteAt"])
                if "lastConfirmedWriteAt" in self.timings else None,
                "writeAttemptedDuringStop": during,
                "verdict": "RPO=0s for confirmed writes: every write answered "
                           "<=T survived (task1, its evidence, its claim and "
                           "task2 all reconciled on the restored volume); the "
                           "write attempted while the writer was stopped was "
                           "impossible (no service), was not accepted and did "
                           "not corrupt the original volume (verified intact)",
            },
            "timings": {k: iso(v) for k, v in sorted(self.timings.items())},
        }

    def _rpo_zero_proven(self):
        ids = {c["id"] for c in (self.host.get("confirmedWrites") or [])}
        return self.task_id in ids and self.task2_id in ids \
            and bool(self.snapshot.get("task1")) and bool(self.snapshot.get("evidence"))

    def finish(self):
        checks = self.checks
        passed = sum(1 for c in checks if c["status"] == "PASS")
        ac1 = all(c["status"] == "PASS" for c in checks if c["ac"] == "AC1")
        ac2 = all(c["status"] == "PASS" for c in checks if c["ac"] == "AC2")
        receipt = {
            "task": "HDB-299",
            "builtAt": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "sourceSha": self.source_sha,
            "binarySha256": self.host.get("binarySha256"),
            "buildReceiptSha256": self.host.get("buildReceiptSha256"),
            "image": {
                "repository": f"{REGISTRY_ALIAS}:5000/{REGISTRY_REPO}",
                "manifestDigest": self.image_manifest_digest,
                "maintenanceRepository": f"{REGISTRY_ALIAS}:5000/{MAINT_REPO}",
                "maintenanceManifestDigest": self.maint_image_digest,
                "pullSource": "local registry:2 sibling on the kind network "
                              "(host loopback publish for podman push); node "
                              "pulled by digest via containerd mirror "
                              "http://registry:5000 (see kind-config.yaml); "
                              "app and maintenance images both by digest",
            },
            "platform": {
                "provider": "podman (KIND_EXPERIMENTAL_PROVIDER=podman)",
                "cluster": CLUSTER,
                "cni": "kindnetd (kind default, disableDefaultCNI=false); "
                       "operator access via kubectl port-forward",
                "storage": "kind bundled local-path provisioner "
                           "(rancher.io/local-path, StorageClass standard); "
                           "original/restored/negative claims all "
                           "ReadWriteOncePod 1Gi on the same StorageClass",
                "podSecurity": "enforce=restricted on app namespace; the "
                               "maintenance Job runs under the same restricted "
                               "posture (non-root, drop ALL, seccomp, "
                               "read-only rootfs, no SA token)",
                "maintenanceJob": "deploy/backup-job/volume-jobs.yaml rendered "
                                  "by this runner; payload "
                                  "deploy/backup-job/volume_job.py via "
                                  "ConfigMap hdb299-volume-job-scripts",
            },
            "backup": self.host.get("backup"),
            "encryption": self.host.get("encryption"),
            "negativeCorruptCiphertext": self.host.get("negativeCorruptCiphertext"),
            "negativeOccupied": self.host.get("negativeOccupied"),
            "measurements": self.measurements(),
            "host": {
                k: v for k, v in self.host.items()
                if k not in ("backup", "encryption", "negativeCorruptCiphertext",
                             "negativeOccupied")
            },
            "checks": checks,
            "commands": self.commands,
            "result": {
                "total": len(checks), "passed": passed,
                "AC1": "PASS" if ac1 else "FAIL",
                "AC2": "PASS" if ac2 else "FAIL",
            },
            "notRun": [
                "Encryption inside the maintenance Job: NOT_RUN. "
                "python:3.12-slim has no cryptography module (probed live) "
                "and openssl enc does not offer AEAD; encryption ran "
                "host-side with AES-256-GCM after extraction, as "
                "deploy/backup-job/README.md declares. The plaintext tar "
                "crossed pod->host in clear over the local kubectl exec "
                "channel of the ephemeral kind node.",
                "CSI-driver RWOP single-writer enforcement (CSI "
                "NodePublish): NOT_RUN, no CSI driver in this stack "
                "(same boundary as HDB-297); writer exclusion here is "
                "the verified scale-to-0 plus RWOP single-mount.",
                "Cilium or other CNI: NOT_RUN; kindnetd only.",
                "Team profile (HDB-293 serve-team/TLS): NOT_RUN; private "
                "profile only, as the task allows.",
                "Multi-node cluster: NOT_RUN (single control-plane node).",
                "External/non-loopback registry or backup destination: "
                "NOT_RUN; registry:2 loopback + kind network only, the "
                "encrypted copy lands on the exercise host.",
                "kind with docker provider: NOT_RUN (podman provider used).",
            ],
        }
        (self.evidence / "receipt.json").write_text(
            json.dumps(receipt, indent=2, sort_keys=True) + "\n")
        print(f"HDB299 exercise: {passed}/{len(checks)} PASS "
              f"AC1={'PASS' if ac1 else 'FAIL'} AC2={'PASS' if ac2 else 'FAIL'} "
              f"RTO={receipt['measurements']['rtoSeconds']}s (work kept at {self.work})")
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
        if runner.host_probe():
            ok = runner.build_image()
            if ok:
                ok = runner.create_cluster()
            if ok:
                ok = runner.start_registry()
            if ok:
                ok = runner.push_image()
            if ok:
                ok = runner.push_maintenance_image()
            if ok:
                ok = runner.install_app()
            if ok:
                ok = runner.seed_writes()
            if ok:
                ok = runner.stop_writer()
            if ok:
                ok = runner.write_during_stop()
            if ok:
                ok = runner.backup_phase()
            if ok:
                ok = runner.host_verify_and_encrypt()
            if ok:
                ok = runner.negative_corrupt_ciphertext()
            if ok:
                ok = runner.negative_corrupt_tar()
            if ok:
                ok = runner.negative_occupied()
            if ok:
                ok = runner.positive_restore()
            if ok:
                ok = runner.deploy_restored_and_reconcile()
            if ok:
                ok = runner.write_after_verify()
            if ok:
                ok = runner.original_intact()
    except Exception:  # fail closed: record, still clean up
        import traceback
        runner.check("exercise_exception", "AC1", False,
                     traceback.format_exc()[-900:])
        ok = False
    finally:
        try:
            runner.cleanup()
        except Exception as exc:
            runner.check("cleanup_exception", "AC1", False, repr(exc))
    runner.key = None
    finished = runner.finish()
    if not args.keep_work:
        shutil.rmtree(runner.work, ignore_errors=True)
    return 0 if (ok and finished) else 1


if __name__ == "__main__":
    sys.exit(main())
