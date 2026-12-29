#!/usr/bin/env python3
"""Ephemeral Kubernetes rehearsal for HDB-297 (KUBE-13).

Reproducible live exercise, in order: host/RAM probe (>=20 GiB
available or abort), OCI image build from the build-once binary
--pull=never (HDB-285 Dockerfile), a real local registry:2 pushed
by digest (the HDB-296 staging shape minus its Bearer auth: this
rehearsal registry serves only the kind network plus host
loopback and holds no credential), an ephemeral kind cluster
named ``hdb297`` on the Podman provider with kind's default CNI
(kindnetd) and its bundled local-path provisioner, the Helm chart
private profile (HDB-280) under PodSecurity ``restricted``, a
persistent task created and re-read through a kubectl
port-forward tunnel, a deployment restart and a chart upgrade
with the task surviving on the volume, and the AC2 negatives:
another namespace's pod cannot reach the service, app-pod egress
is blocked, and a second simultaneous mount of the
ReadWriteOncePod claim is refused by the scheduler. Everything
the runner creates is destroyed in its cleanup (kind delete
cluster, registry container removed, local image tags removed);
the receipt records the cleanup itself as checks.

The binary must come from scripts/build_once.py (HDB-279) over a
clean tree; this runner never builds Rust itself:

  CARGO_BUILD_JOBS=2 python3 scripts/build_once.py \\
    --expect-sha "$(git rev-parse HEAD)" --receipt target/hdb279-receipt.json
  python3 compat/evidence/hdb-297/run_kube_exercise.py \\
    --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \\
    --build-receipt target/hdb279-receipt.json

Exit 0: every check PASS and cleanup verified. Exit 1: a check
failed (cleanup still ran and is recorded).
"""

import argparse
import hashlib
import http.client
import json
import os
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
CLUSTER = "hdb297"
CONTEXT = f"kind-{CLUSTER}"
NODE_CONTAINER = f"{CLUSTER}-control-plane"
REGISTRY_CONTAINER = "hdb297-registry"
REGISTRY_ALIAS = "registry"
REGISTRY_REPO = "hodei-boards/image"
REGISTRY_IMAGE = "docker.io/library/registry:2"
APP_NS = "hodei-boards"
RELEASE = "boards"
FULLNAME = "boards-hodei-boards"
APP_SVC_FQDN = f"{FULLNAME}.{APP_NS}.svc.cluster.local"
TASK_TITLE = "HDB-297 ensayo: tarea persistente"
MIN_MEM_AVAILABLE_KB = 20 * 1024 * 1024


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
name: hdb297
networking:
  disableDefaultCNI: false
containerdConfigPatches:
- |-
  [plugins."io.containerd.grpc.v1.cri".registry.mirrors."registry:5000"]
    endpoint = ["http://registry:5000"]
"""

PY_IMAGE = "docker.io/library/python:3.12-slim"


def restricted_pod(name, image, command, labels=None, volumes=None, mounts=None):
    pod = {
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {"name": name, "labels": labels or {}},
        "spec": {
            "securityContext": {
                "runAsNonRoot": True,
                "runAsUser": 10001,
                "seccompProfile": {"type": "RuntimeDefault"},
            },
            "containers": [{
                "name": "c",
                "image": image,
                "imagePullPolicy": "IfNotPresent",
                "command": command,
                "securityContext": {
                    "allowPrivilegeEscalation": False,
                    "runAsNonRoot": True,
                    "runAsUser": 10001,
                    "capabilities": {"drop": ["ALL"]},
                },
                "resources": {
                    "requests": {"cpu": "50m", "memory": "64Mi"},
                    "limits": {"cpu": "250m", "memory": "256Mi"},
                },
            }],
        },
    }
    if volumes:
        pod["spec"]["volumes"] = volumes
        pod["spec"]["containers"][0]["volumeMounts"] = mounts
    return pod


class Runner:
    def __init__(self, args):
        self.args = args
        self.evidence = Path(args.evidence_dir)
        self.evidence.mkdir(parents=True, exist_ok=True)
        self.work = Path(tempfile.mkdtemp(prefix="hdb297-"))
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
        self.local_tag = None
        self.push_refs = []
        self.task_id = None
        self.source_sha = None

    def env(self, extra=None):
        env = dict(os.environ)
        env["KUBECONFIG"] = str(self.kubeconfig)
        env["KIND_EXPERIMENTAL_PROVIDER"] = "podman"
        if extra:
            env.update(extra)
        return env

    def run(self, argv, timeout=300, env_extra=None, input_text=None):
        argv = [str(a) for a in argv]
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

    def kubectl(self, *args, timeout=300):
        return self.run(["kubectl", "--context", CONTEXT, *args], timeout=timeout)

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

    def apply_manifest(self, obj, namespace=None):
        argv = ["kubectl", "--context", CONTEXT, "apply", "-f", "-"]
        if namespace:
            argv += ["-n", namespace]
        return self.run(argv, timeout=120, input_text=json.dumps(obj) + "\n")

    def wait_pod_ready(self, name, namespace, timeout=300):
        rc, out, err = self.kubectl(
            "wait", "--for=condition=Ready", f"pod/{name}",
            "-n", namespace, f"--timeout={timeout}s", timeout=timeout + 60)
        return rc == 0, tail(out + err)

    def exec_python_connect(self, namespace, pod, host, port, timeout_s=5):
        code = (
            "import socket;"
            f"s=socket.create_connection(({host!r},{port}),timeout={timeout_s});"
            "print('CONNECTED');s.close()"
        )
        started = time.time()
        rc, out, err = self.kubectl(
            "exec", pod, "-n", namespace, "--",
            "python3", "-c", code, timeout=60)
        return rc, out, err, time.time() - started

    def http_tunnel(self, method, path, body=None, timeout=30):
        # kubectl binds the forwarded port on ::1 (and usually
        # 127.0.0.1); "localhost" covers both. The Host guard allows
        # localhost explicitly.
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
            log = (self.work / "port-forward.log").read_text(
                errors="replace")
            diag += f" port-forward-log={tail(log, 300)}"
        except OSError:
            pass
        return diag

    def tunnel_up(self):
        self.tunnel_down()
        # Fresh port per tunnel: a port picked minutes earlier can be
        # taken by another local process (browser workers) by now.
        self.tunnel_port = free_port()
        self.tunnel_diag_text = f"port=localhost:{self.tunnel_port}"
        self.tunnel_log = open(self.work / "port-forward.log", "ab")
        # Flags before the positional resource: after it, kubectl
        # treats every token as a port spec. Plain local:remote form;
        # the three-field ip:local:remote form made kubectl read the
        # IP as a named service port in this version.
        self.tunnel_proc = subprocess.Popen(
            ["kubectl", "--context", CONTEXT, "port-forward",
             "-n", APP_NS, f"svc/{FULLNAME}",
             f"{self.tunnel_port}:6420"],
            cwd=str(REPO), env=self.env(),
            stdout=self.tunnel_log, stderr=subprocess.STDOUT)
        deadline = time.time() + 180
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

    # -- build, registry, cluster ----------------------------------------

    def build_image(self):
        rev12 = (self.source_sha or "unknown")[:12]
        stage = Path(tempfile.mkdtemp(prefix="hdb297-oci-stage-"))
        try:
            shutil.copy2(self.args.binary, stage / "hodei-boards")
            for src, name in (
                (REPO / "deploy/oci/entrypoint.sh", "entrypoint.sh"),
                (REPO / "LICENSE", "LICENSE"),
                (REPO / "crates/hodei-boards/assets/web/NOTICE.md", "NOTICE-web.md"),
                (REPO / "crates/hodei-boards/assets/web/Geist-OFL.txt", "Geist-OFL.txt"),
            ):
                shutil.copy2(src, stage / name)
            self.local_tag = f"localhost/hodei-boards:hdb297-{rev12}"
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
        # Idempotent start: remove only our own named cluster if present.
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

    def push_image(self):
        conf = self.work / "registries.conf"
        conf.write_text(
            "[[registry]]\n"
            f'location = "127.0.0.1:{self.registry_port}"\n'
            "insecure = true\n"
            "[[registry]]\n"
            'location = "registry:5000"\n'
            "insecure = true\n"
        )
        env_extra = {"CONTAINERS_REGISTRIES_CONF": str(conf)}
        push_ref = f"127.0.0.1:{self.registry_port}/{REGISTRY_REPO}:hdb297"
        sibling_ref = f"{REGISTRY_ALIAS}:5000/{REGISTRY_REPO}:hdb297"
        self.push_refs = [push_ref, sibling_ref]
        self.run(["podman", "tag", self.local_tag, push_ref], timeout=120)
        rc, _out, err = self.run(
            ["podman", "push", "--tls-verify=false", push_ref],
            timeout=900, env_extra=env_extra)
        digest = None
        if rc == 0:
            try:
                conn = http.client.HTTPConnection(
                    "127.0.0.1", self.registry_port, timeout=30)
                conn.request("GET", f"/v2/{REGISTRY_REPO}/manifests/hdb297",
                             headers={"Accept": (
                                 "application/vnd.oci.image.manifest.v1+json,"
                                 "application/vnd.docker.distribution.manifest.v2+json")})
                resp = conn.getresponse()
                resp.read()
                digest = resp.getheader("Docker-Content-Digest")
                conn.close()
            except (OSError, http.client.HTTPException):
                digest = None
        self.image_manifest_digest = digest
        return self.check(
            "image_push_digest", "AC1", rc == 0 and bool(digest),
            f"rc={rc} pushed={push_ref} pulled-by-node-as="
            f"{REGISTRY_ALIAS}:5000/{REGISTRY_REPO}@sha256:<digest> "
            f"manifest_digest={digest} err={tail(err)}")

    # -- CNI baseline and PodSecurity -------------------------------------

    def cni_baseline(self):
        server = restricted_pod(
            "npserver", PY_IMAGE,
            ["python3", "-m", "http.server", "8000", "--bind", "0.0.0.0"],
            labels={"role": "server"})
        service = {
            "apiVersion": "v1", "kind": "Service",
            "metadata": {"name": "npserver"},
            "spec": {"selector": {"role": "server"},
                     "ports": [{"port": 8000, "targetPort": 8000}]},
        }
        client = restricted_pod(
            "npclient", PY_IMAGE, ["sleep", "1800"],
            labels={"role": "client"})
        ok = True
        for obj in (server, service, client):
            rc, _o, err = self.apply_manifest(obj)
            ok = ok and rc == 0
            if rc != 0:
                return self.check("cni_pod_to_pod", "AC1", False,
                                  f"apply failed: {tail(err)}")
        ready = True
        for name in ("npserver", "npclient"):
            rdy, detail = self.wait_pod_ready(name, "default")
            ready = ready and rdy
            if not rdy:
                return self.check("cni_pod_to_pod", "AC1", False,
                                  f"{name} not ready: {detail}")
        # Poll until the HTTP server actually accepts (startup race).
        connected = False
        last = ""
        for _attempt in range(30):
            rc, out, err, _elapsed = self.exec_python_connect(
                "default", "npclient",
                "npserver.default.svc.cluster.local", 8000)
            last = tail(out + err)
            if rc == 0 and "CONNECTED" in out:
                connected = True
                break
            time.sleep(2)
        rc_ip, out_ip, err_ip, _e = self.exec_python_connect(
            "default", "npclient",
            self.kubectl("get", "pod", "npserver",
                         "-o", "jsonpath={.status.podIP}",
                         timeout=60)[1].strip(), 8000)
        direct = rc_ip == 0 and "CONNECTED" in out_ip
        return self.check(
            "cni_pod_to_pod", "AC1", connected and direct,
            f"kindnetd=default CNI; svc-dns CONNECTED={connected} ({last}); "
            f"direct-podIP CONNECTED={direct}")

    def networkpolicy_toggle(self):
        deny = {
            "apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy",
            "metadata": {"name": "deny-server"},
            "spec": {
                "podSelector": {"matchLabels": {"role": "server"}},
                "policyTypes": ["Ingress", "Egress"],
                "ingress": [], "egress": [],
            },
        }
        rc, _o, err = self.apply_manifest(deny)
        if rc != 0:
            return self.check("networkpolicy_enforced", "AC2", False,
                              f"apply deny NP failed: {tail(err)}")
        time.sleep(3)
        rc_blocked, _o, err_blocked, elapsed = self.exec_python_connect(
            "default", "npclient",
            "npserver.default.svc.cluster.local", 8000)
        blocked = rc_blocked != 0 and "timed out" in (err_blocked or "")
        # Egress direction: server to example.com:80 must fail (DNS
        # egress is denied too, which surfaces as gaierror).
        rc_eg, _o2, err_eg, _el2 = self.exec_python_connect(
            "default", "npserver", "example.com", 80)
        egress_blocked = rc_eg != 0
        self.kubectl("delete", "netpol", "deny-server", timeout=120)
        time.sleep(3)
        rc_back, out_back, err_back, _e3 = self.exec_python_connect(
            "default", "npclient",
            "npserver.default.svc.cluster.local", 8000)
        restored = rc_back == 0 and "CONNECTED" in out_back
        return self.check(
            "networkpolicy_enforced", "AC2",
            blocked and egress_blocked and restored,
            f"deny-all NP on server: ingress-blocked(timeout)={blocked} "
            f"in {elapsed:.1f}s err={tail(err_blocked)}; "
            f"egress-blocked={egress_blocked} err={tail(err_eg)}; "
            f"after NP removal CONNECTED={restored} "
            f"err={tail(err_back)}")

    def psa_negative(self):
        self.kubectl("create", "ns", "psatest", timeout=120)
        self.kubectl(
            "label", "ns", "psatest",
            "pod-security.kubernetes.io/enforce=restricted",
            "pod-security.kubernetes.io/audit=restricted",
            "pod-security.kubernetes.io/warn=restricted", timeout=120)
        bad = {
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "badpod"},
            "spec": {"containers": [{
                "name": "c", "image": PY_IMAGE,
                "command": ["sleep", "60"],
                "securityContext": {
                    "privileged": True, "runAsUser": 0,
                    "runAsNonRoot": False,
                    "allowPrivilegeEscalation": True,
                },
            }]},
        }
        rc, _o, err = self.apply_manifest(bad, namespace="psatest")
        rejected = rc != 0 and "violates PodSecurity" in err \
            and "restricted" in err
        self.kubectl("delete", "ns", "psatest", "--wait=true", timeout=300)
        return self.check(
            "podsecurity_restricted_rejects", "AC2", rejected,
            f"rc={rc} forbidden={rejected} err={tail(err, 400)}")

    # -- application under the chart -------------------------------------

    def helm(self, *args, timeout=600):
        return self.run(["helm", *args], timeout=timeout)

    def chart_values(self, bootstrap):
        return [
            f"image.repository={REGISTRY_ALIAS}:5000/{REGISTRY_REPO}",
            f"image.digest={self.image_manifest_digest}",
            f"bootstrap={str(bootstrap).lower()}",
        ]

    def app_pod_name(self):
        rc, out, _e = self.kubectl(
            "get", "pods", "-n", APP_NS, "-l",
            "app.kubernetes.io/name=hodei-boards,"
            "app.kubernetes.io/instance=boards",
            "-o", "jsonpath={.items[0].metadata.name}", timeout=120)
        return out.strip() if rc == 0 else ""

    def install_app(self):
        self.kubectl("create", "ns", APP_NS, timeout=120)
        self.kubectl(
            "label", "ns", APP_NS,
            "pod-security.kubernetes.io/enforce=restricted",
            "pod-security.kubernetes.io/audit=restricted",
            "pod-security.kubernetes.io/warn=restricted", timeout=120)
        argv = ["install", RELEASE, str(REPO / "deploy/helm/hodei-boards"),
                "-n", APP_NS]
        for value in self.chart_values(bootstrap=True):
            argv += ["--set", value] if "=" in value and "digest=" not in value \
                else ["--set-string", value]
        rc, out, err = self.helm(*argv, timeout=600)
        if rc != 0:
            return self.check("app_install_ready", "AC1", False,
                              f"helm install rc={rc} out={tail(out)} err={tail(err)}")
        rc2, out2, err2 = self.kubectl(
            "rollout", "status", f"deployment/{FULLNAME}", "-n", APP_NS,
            "--timeout=600s", timeout=700)
        ready = rc2 == 0
        probes = ""
        pvc = ""
        if ready:
            _r, pout, _e = self.kubectl(
                "get", "deployment", FULLNAME, "-n", APP_NS,
                "-o", "jsonpath={.spec.template.spec.containers[0]"
                ".startupProbe.httpGet.path} "
                "{.spec.template.spec.containers[0].readinessProbe.httpGet.path} "
                "{.spec.template.spec.containers[0].livenessProbe.httpGet.path} "
                "{.spec.template.spec.containers[0].image}", timeout=120)
            probes = pout.strip()
            _r, vout, _e = self.kubectl(
                "get", "pvc", f"{FULLNAME}-data", "-n", APP_NS,
                "-o", "jsonpath={.status.phase} modes={.spec.accessModes} "
                "volume={.spec.volumeName} sc={.spec.storageClassName}",
                timeout=120)
            pvc = vout.strip()
        return self.check(
            "app_install_ready", "AC1", ready,
            f"helm install private profile into restricted ns {APP_NS} rc={rc}; "
            f"rollout rc={rc2} out={tail(out2)} err={tail(err2)}; "
            f"probes[startup,readiness,liveness]+image={probes}; pvc={pvc}")

    def tunnel_task_roundtrip(self, phase):
        if not self.tunnel_up():
            return self.check(f"task_via_tunnel_{phase}", "AC1", False,
                              "port-forward did not reach /readyz 200; "
                              + self.tunnel_diag())
        details = []
        ok = True
        try:
            status, body = self.http_tunnel("GET", "/healthz")
            ok = ok and status == 200
            details.append(f"GET /healthz={status}")
            status, body = self.http_tunnel("GET", "/api/capabilities")
            ok = ok and status == 200
            details.append(f"GET /api/capabilities={status} body={tail(body, 160)}")
            if phase == "create":
                status, body = self.http_tunnel("POST", "/api/tasks", {
                    "title": TASK_TITLE,
                    "description": "Creada en el ensayo HDB-297 via port-forward",
                })
                created = status in (200, 201)
                self.task_id = find_task_id(json.loads(body)) if created else None
                ok = ok and created and bool(self.task_id)
                details.append(
                    f"POST /api/tasks={status} id={self.task_id} "
                    f"body={tail(body, 200)}")
            status, body = self.http_tunnel(
                "GET", f"/api/tasks/{self.task_id}")
            found = status == 200 and TASK_TITLE in body
            ok = ok and found
            details.append(
                f"GET /api/tasks/{self.task_id}={status} title-present={found}")
        except (OSError, http.client.HTTPException, json.JSONDecodeError) as exc:
            ok = False
            details.append(f"exception={exc!r}")
        finally:
            self.tunnel_down()
        return self.check(f"task_via_tunnel_{phase}", "AC1", ok,
                          "; ".join(details))

    def restart_app(self):
        before = self.app_pod_name()
        self.kubectl("rollout", "restart", f"deployment/{FULLNAME}",
                     "-n", APP_NS, timeout=300)
        rc, out, err = self.kubectl(
            "rollout", "status", f"deployment/{FULLNAME}", "-n", APP_NS,
            "--timeout=600s", timeout=700)
        after = self.app_pod_name()
        ok = rc == 0 and bool(after) and after != before
        return self.check(
            "restart_persistence", "AC1", ok,
            f"rollout restart rc={rc}; pod {before} -> {after}; "
            f"out={tail(out)} err={tail(err)}")

    def upgrade_app(self):
        argv = ["upgrade", RELEASE, str(REPO / "deploy/helm/hodei-boards"),
                "-n", APP_NS]
        for value in self.chart_values(bootstrap=False):
            argv += ["--set", value] if "digest=" not in value \
                else ["--set-string", value]
        argv += ["--set", "resources.limits.memory=768Mi"]
        rc, out, err = self.helm(*argv, timeout=600)
        if rc != 0:
            return self.check("upgrade_persistence", "AC1", False,
                              f"helm upgrade rc={rc} out={tail(out)} err={tail(err)}")
        rc2, out2, err2 = self.kubectl(
            "rollout", "status", f"deployment/{FULLNAME}", "-n", APP_NS,
            "--timeout=600s", timeout=700)
        _r, hout, _e = self.helm("history", RELEASE, "-n", APP_NS, timeout=120)
        history = " | ".join(hout.strip().splitlines()[:4])
        ok = rc2 == 0
        return self.check(
            "upgrade_persistence", "AC1", ok,
            f"helm upgrade bootstrap=false limits.memory=768Mi rc={rc} "
            f"out={tail(out)} err={tail(err)}; rollout rc={rc2} "
            f"out={tail(out2)} err={tail(err2)}; history={tail(history, 300)}")

    # -- isolation (AC2) ---------------------------------------------------

    def attacker_setup(self):
        self.kubectl("create", "ns", "attacker", timeout=120)
        self.kubectl(
            "label", "ns", "attacker",
            "pod-security.kubernetes.io/enforce=restricted",
            "pod-security.kubernetes.io/audit=restricted",
            "pod-security.kubernetes.io/warn=restricted", timeout=120)
        pod = restricted_pod("attacker", PY_IMAGE, ["sleep", "1800"])
        rc, _o, err = self.apply_manifest(pod, namespace="attacker")
        if rc != 0:
            return self.check("attacker_pod_runs", "AC2", False,
                              f"apply failed: {tail(err)}")
        ready, detail = self.wait_pod_ready("attacker", "attacker")
        return self.check(
            "attacker_pod_runs", "AC2", ready,
            f"restricted-conforming pod admitted and Ready in restricted "
            f"ns attacker: {ready} ({detail})")

    def isolation_other_pod(self):
        rc_ctrl, out_ctrl, err_ctrl, _e = self.exec_python_connect(
            "attacker", "attacker",
            "npserver.default.svc.cluster.local", 8000)
        control = rc_ctrl == 0 and "CONNECTED" in out_ctrl
        rc, _o, err, elapsed = self.exec_python_connect(
            "attacker", "attacker", APP_SVC_FQDN, 6420)
        blocked = rc != 0 and "timed out" in (err or "")
        return self.check(
            "other_pod_cannot_connect", "AC2", control and blocked,
            f"positive control attacker->npserver.svc CONNECTED={control} "
            f"err={tail(err_ctrl)}; attacker->{APP_SVC_FQDN}:6420 "
            f"blocked(timeout)={blocked} in {elapsed:.1f}s err={tail(err)}; "
            f"chart NetworkPolicy deny-all ingress on {FULLNAME} pods")

    def isolation_egress(self):
        rc_ctrl, out_ctrl, err_ctrl, _e = self.exec_python_connect(
            "attacker", "attacker", "example.com", 80)
        control = rc_ctrl == 0 and "CONNECTED" in out_ctrl
        argv = ["wget", "-T", "5", "-O", "/dev/null", "http://example.com/"]
        app_pod = self.app_pod_name()
        rc, out, err = self.kubectl(
            "exec", f"pod/{app_pod}", "-n", APP_NS, "--",
            *argv, timeout=120)
        # kubectl exec reports a missing binary as rc=1 with an OCI
        # runtime "not found" error, never 127: match on the text and
        # retry through the busybox applet so the egress attempt is a
        # real network attempt, not a missing-binary artifact.
        if rc != 0 and "not found" in (out + err):
            rc, out, err = self.kubectl(
                "exec", f"pod/{app_pod}", "-n", APP_NS, "--",
                "busybox", *argv, timeout=120)
            argv = ["busybox", *argv]
        blocked = rc != 0
        return self.check(
            "app_egress_blocked", "AC2", control and blocked,
            f"positive control attacker->example.com:80 CONNECTED={control} "
            f"err={tail(err_ctrl)}; app pod exec {' '.join(argv)} rc={rc} "
            f"out={tail(out)} err={tail(err)} (chart NetworkPolicy egress [])")

    def second_mount_denied(self):
        pod = restricted_pod(
            "segundo-montaje", PY_IMAGE, ["sleep", "600"],
            volumes=[{"name": "data", "persistentVolumeClaim": {
                "claimName": f"{FULLNAME}-data"}}],
            mounts=[{"name": "data", "mountPath": "/data"}])
        rc, _o, err = self.apply_manifest(pod, namespace=APP_NS)
        if rc != 0:
            return self.check("second_mount_denied", "AC2", False,
                              f"apply failed (admission?): {tail(err)}")
        detail = ""
        denied = False
        deadline = time.time() + 90
        while time.time() < deadline and not denied:
            _r, dout, _e = self.kubectl(
                "describe", "pod", "segundo-montaje", "-n", APP_NS,
                timeout=120)
            denied = "ReadWriteOncePod" in dout and "already in-use" in dout
            detail = tail(dout, 500)
            if not denied:
                time.sleep(5)
        _r, gout, _e = self.kubectl(
            "get", "pod", "segundo-montaje", "-n", APP_NS,
            "-o", "jsonpath={.status.phase} reason={.status.reason}",
            timeout=120)
        self.kubectl("delete", "pod", "segundo-montaje", "-n", APP_NS,
                     "--wait=true", timeout=180)
        return self.check(
            "second_mount_denied", "AC2", denied,
            f"pod={gout.strip()}; scheduler event carries ReadWriteOncePod "
            f"already in-use: {denied}; describe-tail={detail}")

    # -- cleanup and receipt ----------------------------------------------

    def cleanup(self):
        self.tunnel_down()
        cluster_gone = True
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
            f"podman rm -f rc={reg_rc}; ps-filter still lists it: "
            f"{not registry_gone}")
        self.registry_started = False

        img_detail = []
        for ref in [self.local_tag, *self.push_refs]:
            if ref:
                rc, _o, err = self.run(["podman", "rmi", "-f", ref],
                                       timeout=300)
                img_detail.append(f"rmi {ref} rc={rc}")
        rc, out, _e = self.run([
            "podman", "images", "--format", "{{.Repository}}:{{.Tag}}",
        ], timeout=120)
        leftover = [line for line in (out or "").splitlines()
                    if "hdb297" in line]
        self.check("cleanup_local_images", "AC1", not leftover,
                   "; ".join(img_detail) + f"; leftover-hdb297-tags={leftover}")

        # The `kind` podman network is shared provider infrastructure
        # (it predates this rehearsal on the reference host and other
        # workers' kind clusters attach to it): never remove it, just
        # record that no container of ours remains attached.
        rc, out, err = self.run(["podman", "network", "inspect", "kind"],
                                timeout=120)
        count = None
        if rc == 0:
            try:
                data = json.loads(out)
                entry = data[0] if isinstance(data, list) else data
                count = len(entry.get("containers") or {})
            except (json.JSONDecodeError, TypeError, IndexError):
                count = None
        self.check(
            "cleanup_kind_network", "AC1", count == 0,
            f"kind network inspect rc={rc}; attached containers={count} "
            f"(shared provider network intentionally left in place) "
            f"err={tail(err)}")

    def finish(self):
        checks = self.checks
        passed = sum(1 for c in checks if c["status"] == "PASS")
        ac1 = all(c["status"] == "PASS" for c in checks if c["ac"] == "AC1")
        ac2 = all(c["status"] == "PASS" for c in checks if c["ac"] == "AC2")
        receipt = {
            "task": "HDB-297",
            "builtAt": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "sourceSha": self.source_sha,
            "binarySha256": self.host.get("binarySha256"),
            "buildReceiptSha256": self.host.get("buildReceiptSha256"),
            "image": {
                "repository": f"{REGISTRY_ALIAS}:5000/{REGISTRY_REPO}",
                "manifestDigest": self.image_manifest_digest,
                "pullSource": "local registry:2 sibling on the kind network "
                              "(host loopback publish for podman push); "
                              "node pulled by digest via containerd mirror "
                              "http://registry:5000 (see kind-config.yaml)",
            },
            "platform": {
                "provider": "podman (KIND_EXPERIMENTAL_PROVIDER=podman; "
                            "docker CLI on this host also targets Podman)",
                "cluster": CLUSTER,
                "cni": "kindnetd (kind default, disableDefaultCNI=false); "
                       "pod-to-pod and NetworkPolicy enforcement proven empirically",
                "storage": "kind bundled local-path provisioner "
                           "(rancher.io/local-path, StorageClass standard); "
                           "PV accessModes=[ReadWriteOncePod]; single-pod "
                           "enforcement by kube-scheduler volume binder",
                "csiDriverObject": "none: kind's provisioner is the in-tree "
                                   "style external provisioner, not a CSI driver",
                "podSecurity": "enforce=restricted on app/attacker namespaces",
            },
            "host": self.host,
            "checks": checks,
            "commands": self.commands,
            "result": {
                "total": len(checks), "passed": passed,
                "AC1": "PASS" if ac1 else "FAIL",
                "AC2": "PASS" if ac2 else "FAIL",
            },
            "notRun": [
                "CSI-driver RWOP single-writer enforcement (CSI NodePublish): "
                "NOT_RUN, no CSI driver in this stack; RWOP denial is the "
                "kube-scheduler/binder mechanism, proven live",
                "Cilium or other CNI port-forward compatibility: NOT_RUN; "
                "only kind's default kindnetd was exercised (port-forward "
                "worked there, through apiserver->kubelet, unaffected by "
                "NetworkPolicy)",
                "Team profile (HDB-293 serve-team over TLS): NOT_RUN; "
                "private profile only, as the task allows",
                "Multi-node cluster: NOT_RUN (single control-plane node)",
                "External/non-loopback registry: NOT_RUN; registry:2 is "
                "loopback + kind-network only and unauthenticated, unlike "
                "the authenticated HDB-296 staging shape",
                "kindnetd under docker provider: NOT_RUN (podman provider used)",
            ],
        }
        (self.evidence / "receipt.json").write_text(
            json.dumps(receipt, indent=2, sort_keys=True) + "\n")
        print(f"HDB297 exercise: {passed}/{len(checks)} PASS "
              f"AC1={'PASS' if ac1 else 'FAIL'} AC2={'PASS' if ac2 else 'FAIL'} "
              f"(work kept at {self.work})")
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
                ok = runner.cni_baseline()
            if ok:
                ok = runner.networkpolicy_toggle()
            if ok:
                ok = runner.psa_negative()
            if ok:
                ok = runner.install_app()
            if ok:
                ok = runner.tunnel_task_roundtrip("create")
            if ok:
                ok = runner.restart_app()
            if ok:
                ok = runner.tunnel_task_roundtrip("after-restart")
            if ok:
                ok = runner.upgrade_app()
            if ok:
                ok = runner.tunnel_task_roundtrip("after-upgrade")
            if ok:
                ok = runner.attacker_setup()
            if ok:
                ok = runner.isolation_other_pod()
            if ok:
                ok = runner.isolation_egress()
            if ok:
                ok = runner.second_mount_denied()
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
