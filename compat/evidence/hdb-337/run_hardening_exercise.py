#!/usr/bin/env python3
"""Live hardening exercise for the promotion gate (HDB-337).

Ephemeral kind cluster ``hdb337`` (Podman provider) plus a local
``registry:2``: install the private profile from the OCI chart,
run the hardened gate in NORMAL mode (no --lab-mode; the chart
digest is derived by the gate from the registry), then replay the
three live negatives admitted as gaps in HDB-305 (live NodePort
service, Group -> cluster-admin binding, 2 live replicas), each
followed by restoration, and probe NetworkPolicy enforcement with
real traffic (30 connection attempts from a pod outside the
selector to a deny-all-selected listener; the gate passes
enforcement only if that traffic is actually denied, never by
CNI/DaemonSet name). Everything created here is destroyed at end.

The application image is reused from an existing local tag
(``--source-image``): another worker may be building on this
machine and the gate exercise covers chart/gate behaviour, not a
new binary. The reuse and both digests are recorded in the
receipt.

  python3 compat/evidence/hdb-337/run_hardening_exercise.py

Exit 0: every check PASS (enforcement probe honestly NOT_RUN
counts as its own declared check) and cleanup verified.
"""

import argparse
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
CLUSTER = "hdb337"
CONTEXT = f"kind-{CLUSTER}"
REGISTRY_CONTAINER = "hdb337-registry"
NS = "hdb337-priv"
RELEASE = "boards"
FULLNAME = "boards-hodei-boards"
MIN_MEM_AVAILABLE_KB = 20 * 1024 * 1024


def tail(text, limit=300):
    flat = " ".join((text or "").split())
    return flat[-limit:] if len(flat) <= limit else flat[-limit:]


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Runner:
    def __init__(self, args):
        self.args = args
        self.evidence = Path(args.evidence_dir)
        self.evidence.mkdir(parents=True, exist_ok=True)
        self.work = Path(tempfile.mkdtemp(prefix="hdb337-"))
        self.kubeconfig = self.work / "kubeconfig"
        self.registry_port = free_port()
        self.checks = []
        self.commands = []
        self.host = {}
        self.phases = {}
        self.cluster_created = False
        self.registry_started = False
        self.image_digest = None
        self.chart_version = None
        self.chart_digest_pushed = None
        self.chart_digest_header = None
        self.manifest_url = None
        self.rendered_path = None
        self.gate_positive_entry = None
        self.gate_negatives = []
        self.probe = {}
        self.push_refs = []
        self.source_image = args.source_image

    def env(self, extra=None):
        env = dict(os.environ)
        env["KUBECONFIG"] = str(self.kubeconfig)
        env["KIND_EXPERIMENTAL_PROVIDER"] = "podman"
        if extra:
            env.update(extra)
        return env

    def run(self, argv, timeout=300, record=True, check=False):
        argv = [str(a) for a in argv]
        if record:
            self.commands.append(" ".join(argv))
        proc = subprocess.run(argv, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, text=True,
                              timeout=timeout, env=self.env())
        if check and proc.returncode != 0:
            raise RuntimeError(
                f"{' '.join(argv)} rc={proc.returncode}: "
                f"{tail(proc.stderr or proc.stdout)}")
        return proc

    def kubectl(self, *args, **kwargs):
        return self.run(["kubectl", "--context", CONTEXT, *args], **kwargs)

    def record(self, check_id, ac, status, detail):
        self.checks.append({"ac": ac, "id": check_id,
                            "status": status, "detail": detail})

    # -- phases -----------------------------------------------------
    def host_probe(self):
        meminfo = Path("/proc/meminfo").read_text(encoding="utf-8")
        available_kb = 0
        for line in meminfo.splitlines():
            if line.startswith("MemAvailable:"):
                available_kb = int(line.split()[1])
        versions = {}
        for name, argv in (("kind", ["kind", "version"]),
                           ("helm", ["helm", "version", "--short"]),
                           ("kubectl", ["kubectl", "version", "--client"]),
                           ("podman", ["podman", "version", "--format",
                                       "{{.Client.Version}}"])):
            proc = self.run(argv, timeout=60, record=False)
            versions[name] = tail(proc.stdout, 80)
        tests = self.run([sys.executable,
                          str(REPO / "deploy/promotion/test_check_promotion.py")],
                         timeout=300, record=False)
        match = re.search(r"passed=(\d+) failed=(\d+)",
                          tests.stdout or "")
        passed = match.group(1) if match else "?"
        failed = match.group(2) if match else "?"
        self.host = {"memAvailableKb": available_kb, "versions": versions,
                     "offlineTests": f"passed={passed} failed={failed}",
                     "sourceImage": self.source_image}
        ok = (available_kb >= MIN_MEM_AVAILABLE_KB
              and tests.returncode == 0)
        self.record("host_probe", "AC1", "PASS" if ok else "FAIL",
                    f"MemAvailable={available_kb} kB (threshold "
                    f"{MIN_MEM_AVAILABLE_KB}); versions={versions}; "
                    f"offline tests rc={tests.returncode} "
                    f"passed={passed} failed={failed}")
        if available_kb < MIN_MEM_AVAILABLE_KB:
            raise RuntimeError("MemAvailable below 20 GiB; refusing")

    def kind_and_registry(self):
        config = Path(__file__).resolve().parent / "kind-config.yaml"
        proc = self.run(["kind", "create", "cluster", "--config",
                         str(config), "--kubeconfig",
                         str(self.kubeconfig)], timeout=600)
        self.cluster_created = proc.returncode == 0
        self.record("kind_create", "AC1",
                    "PASS" if self.cluster_created else "FAIL",
                    f"rc={proc.returncode} err={tail(proc.stderr)}")
        if not self.cluster_created:
            raise RuntimeError("kind create failed")
        # Join the network the kind node container is actually on
        # (pattern from HDB-304): a stale "kind" network from another
        # cluster would leave the registry unreachable from the node.
        network = ""
        inspect = self.run(["podman", "inspect",
                            f"{CLUSTER}-control-plane", "--format",
                            "{{json .NetworkSettings.Networks}}"],
                           timeout=60, record=False)
        if inspect.returncode == 0:
            try:
                nets = json.loads(inspect.stdout or "{}")
                if "kind" in nets:
                    network = "kind"
                elif nets:
                    network = sorted(nets)[0]
            except json.JSONDecodeError:
                network = ""
        if not network:
            raise RuntimeError(f"kind node network not found: "
                               f"{tail(inspect.stdout)} "
                               f"{tail(inspect.stderr)}")
        proc = self.run(["podman", "run", "-d", "--name",
                         REGISTRY_CONTAINER, "--network", network,
                         "--network-alias", "registry", "-p",
                         f"127.0.0.1:{self.registry_port}:5000",
                         "docker.io/library/registry:2"], timeout=120)
        self.registry_started = proc.returncode == 0
        healthy = False
        for _ in range(30):
            try:
                with urllib.request.urlopen(
                        f"http://127.0.0.1:{self.registry_port}/v2/",
                        timeout=10) as resp:
                    healthy = resp.status == 200
                    break
            except Exception:
                time.sleep(2)
        dns = self.run(["podman", "exec", f"{CLUSTER}-control-plane",
                        "getent", "hosts", "registry"],
                       timeout=60, record=False)
        dns_out = tail((dns.stdout or "") + (dns.stderr or ""), 120)
        ok = self.registry_started and healthy
        self.record("registry_start", "AC1", "PASS" if ok else "FAIL",
                    f"rc={proc.returncode} host_port="
                    f"127.0.0.1:{self.registry_port} healthy={healthy} "
                    f"node-dns-registry rc={dns.returncode} {dns_out}")
        if not ok:
            raise RuntimeError("registry start failed")
        self.phases["registryPort"] = self.registry_port

    def push_image(self, source_ref, repo):
        push_ref = f"127.0.0.1:{self.registry_port}/{repo}:hdb337"
        self.push_refs.append(push_ref)
        self.run(["podman", "tag", source_ref, push_ref],
                 timeout=120, check=True)
        proc = self.run(["podman", "push", "--tls-verify=false",
                         push_ref], timeout=600)
        if proc.returncode != 0:
            raise RuntimeError(f"push {push_ref} rc={proc.returncode}: "
                               f"{tail(proc.stderr)}")
        # Authoritative digest: Docker-Content-Digest of the pushed
        # tag in THIS registry. RepoDigests[0] can point at the
        # source image's original index digest (multi-arch sources),
        # which does not exist as a manifest in the new registry.
        url = (f"http://127.0.0.1:{self.registry_port}/v2/{repo}"
               "/manifests/hdb337")
        request = urllib.request.Request(url, method="HEAD", headers={
            "Accept": "application/vnd.oci.image.index.v1+json, "
                      "application/vnd.oci.image.manifest.v1+json, "
                      "application/vnd.docker.distribution.manifest.v2+json"})
        with urllib.request.urlopen(request, timeout=30) as resp:
            digest = (resp.headers.get("Docker-Content-Digest") or "").strip()
        if not re.match(r"^sha256:[a-f0-9]{64}$", digest):
            raise RuntimeError(f"bad digest for {push_ref}: {digest!r}")
        return digest

    def publish_artifacts(self):
        self.image_digest = self.push_image(
            self.source_image, "hodei-boards/image")
        probe_digest = self.push_image(
            "docker.io/library/python:3.12-slim", "hodei-boards/probe")
        self.phases["probeImageDigest"] = probe_digest
        chart_yaml = (REPO / "deploy/helm/hodei-boards/Chart.yaml") \
            .read_text(encoding="utf-8")
        self.chart_version = re.search(r"^version:\s*(\S+)", chart_yaml,
                                       re.M).group(1)
        charts_dir = self.work / "charts"
        charts_dir.mkdir(parents=True, exist_ok=True)
        package = self.run(["helm", "package",
                            str(REPO / "deploy/helm/hodei-boards"),
                            "--destination",
                            str(charts_dir)], timeout=120)
        if package.returncode != 0:
            raise RuntimeError(f"helm package rc={package.returncode}")
        tgz = charts_dir / f"hodei-boards-{self.chart_version}.tgz"
        push = self.run(["helm", "push", str(tgz),
                         f"oci://127.0.0.1:{self.registry_port}/charts",
                         "--plain-http"], timeout=300)
        pushed = re.search(r"^Digest:\s*(\S+)", push.stdout or "", re.M)
        self.chart_digest_pushed = pushed.group(1) if pushed else None
        self.manifest_url = (
            f"http://127.0.0.1:{self.registry_port}"
            f"/v2/charts/hodei-boards/manifests/{self.chart_version}")
        request = urllib.request.Request(
            self.manifest_url, method="HEAD", headers={
                "Accept": "application/vnd.oci.image.manifest.v1+json"})
        with urllib.request.urlopen(request, timeout=30) as resp:
            self.chart_digest_header = resp.headers.get(
                "Docker-Content-Digest")
        pulled_dir = self.work / "pulled"
        pulled_dir.mkdir(parents=True, exist_ok=True)
        pull = self.run(["helm", "pull",
                         f"oci://127.0.0.1:{self.registry_port}"
                         "/charts/hodei-boards", "--version",
                         self.chart_version, "--plain-http",
                         "--destination", str(pulled_dir)], timeout=300)
        pulled = pulled_dir / f"hodei-boards-{self.chart_version}.tgz"
        self.rendered_path = self.work / "rendered.yaml"
        render = self.run(
            ["helm", "template", RELEASE, str(pulled), "--namespace", NS,
             "--set", "image.repository=registry:5000/hodei-boards/image",
             "--set-string", f"image.digest={self.image_digest}",
             "--set", "bootstrap=true"], timeout=120)
        if render.returncode == 0:
            self.rendered_path.write_text(render.stdout, encoding="utf-8")
        ok = (pull.returncode == 0 and render.returncode == 0
              and self.chart_digest_pushed
              and self.chart_digest_pushed == self.chart_digest_header)
        self.phases["chart"] = {
            "version": self.chart_version,
            "digestPushed": self.chart_digest_pushed,
            "digestRegistryHeader": self.chart_digest_header,
            "pullRc": pull.returncode, "renderRc": render.returncode,
            "pullErr": tail(pull.stderr), "renderErr": tail(render.stderr)}
        self.record("artifacts_published_by_digest", "AC1/AC3",
                    "PASS" if ok else "FAIL",
                    f"image=registry:5000/hodei-boards/image@"
                    f"{self.image_digest} source={self.source_image}; "
                    f"chart pushed={self.chart_digest_pushed} "
                    f"header={self.chart_digest_header} "
                    f"pullRc={pull.returncode} renderRc={render.returncode}")
        if not ok:
            raise RuntimeError("artifact publication failed")

    def install(self):
        self.kubectl("create", "namespace", NS, timeout=120, check=True)
        self.kubectl("label", "namespace", NS,
                     "pod-security.kubernetes.io/enforce=restricted",
                     "pod-security.kubernetes.io/audit=restricted",
                     "pod-security.kubernetes.io/warn=restricted",
                     timeout=120, check=True)
        pulled = self.work / "pulled" / \
            f"hodei-boards-{self.chart_version}.tgz"
        proc = self.run(
            ["helm", "install", RELEASE,
             f"oci://127.0.0.1:{self.registry_port}/charts/hodei-boards",
             "--version", self.chart_version, "--plain-http",
             "--namespace", NS,
             "--set", "image.repository=registry:5000/hodei-boards/image",
             "--set-string", f"image.digest={self.image_digest}",
             "--set", "bootstrap=true"],
            timeout=300)
        rollout = self.kubectl(
            "-n", NS, "rollout", "status", f"deployment/{FULLNAME}",
            "--timeout=300s", timeout=360)
        pod_diag = ""
        if rollout.returncode != 0:
            pods = self.kubectl("-n", NS, "get", "pods", "-o", "wide",
                                timeout=60, record=False)
            desc = self.kubectl("-n", NS, "describe",
                                f"deployment/{FULLNAME}",
                                timeout=60, record=False)
            pod_diag = (f"pods={tail(pods.stdout, 250)} "
                        f"describe-tail={tail(desc.stdout, 500)}")
        self.record("install_from_oci", "AC6",
                    "PASS" if proc.returncode == 0 else "FAIL",
                    f"helm install rc={proc.returncode} err="
                    f"{tail(proc.stderr)}; rollout rc="
                    f"{rollout.returncode} out={tail(rollout.stdout)} "
                    f"{pod_diag}")
        if proc.returncode != 0:
            raise RuntimeError("helm install failed")
        self.phases["install"] = {"rc": proc.returncode,
                                  "rolloutRc": rollout.returncode}

    def gather(self, tag):
        snapshot = self.work / f"snapshot-{tag}.json"
        evidence = self.work / f"csi-{tag}.json"
        proc = self.run([sys.executable,
                         str(REPO / "deploy/promotion/gather_snapshot.py"),
                         "--namespace", NS,
                         "--claim", f"{FULLNAME}-data",
                         "--context", CONTEXT,
                         "--kubeconfig", str(self.kubeconfig),
                         "--out", str(snapshot),
                         "--csi-evidence-out", str(evidence)],
                        timeout=300)
        if proc.returncode != 0:
            raise RuntimeError(f"gather {tag} rc={proc.returncode}: "
                               f"{tail(proc.stderr)}")
        return snapshot, evidence

    def gate(self, tag, evidence_path, extra=None):
        snapshot, _ = self.gather(tag)
        argv = [sys.executable, str(REPO / "deploy/promotion/check_promotion.py"),
                "check", "--rendered", str(self.rendered_path),
                "--cluster", str(snapshot), "--namespace", NS,
                "--expected-image-repository",
                "registry:5000/hodei-boards/image",
                "--expected-image-digest", self.image_digest,
                "--expected-chart-digest", self.chart_digest_pushed,
                "--chart-manifest-url", self.manifest_url,
                "--csi-evidence", str(evidence_path)]
        if extra:
            argv += extra
        proc = self.run(argv, timeout=300)
        try:
            verdict = json.loads(proc.stdout)
        except (TypeError, json.JSONDecodeError):
            verdict = {"verdict": "UNPARSED", "raw": tail(proc.stdout),
                       "stderr": tail(proc.stderr)}
        entry = {"tag": tag, "rc": proc.returncode,
                 "verdict": verdict.get("verdict"),
                 "labMode": verdict.get("labMode"),
                 "failedCodes": verdict.get("failedCodes"),
                 "failedChecks": [
                     {"id": c.get("id"), "code": c.get("code"),
                      "detail": c.get("detail")}
                     for c in verdict.get("checks") or []
                     if c.get("status") == "FAIL"],
                 "notRunCodes": verdict.get("notRunCodes"),
                 "chartDigestSource": (verdict.get("inputs") or {})
                 .get("chartDigestSource")}
        return entry, proc

    def gate_positive(self):
        _snap, evidence = self.gather("positive")
        entry, _proc = self.gate("positive", evidence)
        # gate() re-gathers; keep the first evidence file consistent:
        self.gate_positive_entry = entry
        ok = (entry["rc"] == 0 and entry["verdict"] == "PROMOTE"
              and entry["labMode"] is False
              and entry["chartDigestSource"] == "registry")
        self.record("gate_positive_normal_mode", "AC1/AC3/AC6",
                    "PASS" if ok else "FAIL",
                    f"rc={entry['rc']} verdict={entry['verdict']} "
                    f"labMode={entry['labMode']} chartSource="
                    f"{entry['chartDigestSource']} failed="
                    f"{entry['failedCodes']} notRun={entry['notRunCodes']}")

    def negative(self, check_id, ac, code, mutate, restore):
        mutate()
        try:
            _snap, evidence = self.gather(check_id)
            entry, _proc = self.gate(check_id, evidence)
            self.gate_negatives.append(entry)
            ok = (entry["rc"] == 1 and entry["verdict"] == "DENY"
                  and code in (entry["failedCodes"] or []))
            self.record(check_id, ac, "PASS" if ok else "FAIL",
                        f"expected {code}; rc={entry['rc']} "
                        f"failed={entry['failedCodes']}")
        finally:
            restore()

    def negatives(self):
        def nodeport_on():
            self.kubectl("-n", NS, "patch", "svc", FULLNAME,
                         "-p", '{"spec":{"type":"NodePort"}}',
                         timeout=120, check=True)

        def nodeport_off():
            self.kubectl("-n", NS, "patch", "svc", FULLNAME,
                         "-p", '{"spec":{"type":"ClusterIP"}}',
                         timeout=120)

        self.negative("gate_denies_live_nodeport", "AC2",
                      "service-nodeport-exposed", nodeport_on,
                      nodeport_off)

        binding = self.work / "group-binding.yaml"
        binding.write_text(
            "apiVersion: rbac.authorization.k8s.io/v1\n"
            "kind: ClusterRoleBinding\nmetadata:\n"
            "  name: hdb337-neg-group\nroleRef:\n"
            "  apiGroup: rbac.authorization.k8s.io\n"
            "  kind: ClusterRole\n  name: cluster-admin\nsubjects:\n"
            "- kind: Group\n  name: system:masters\n", encoding="utf-8")

        def group_on():
            self.kubectl("apply", "-f", str(binding), timeout=120,
                         check=True)

        def group_off():
            self.kubectl("delete", "clusterrolebinding",
                         "hdb337-neg-group", "--ignore-not-found=true",
                         timeout=120)

        self.negative("gate_denies_group_binding", "AC2",
                      "broad-credentials-group-binding", group_on,
                      group_off)

        def replicas_two():
            self.kubectl("-n", NS, "scale", f"deployment/{FULLNAME}",
                         "--replicas=2", timeout=120, check=True)

        def replicas_one():
            self.kubectl("-n", NS, "scale", f"deployment/{FULLNAME}",
                         "--replicas=1", timeout=120)

        self.negative("gate_denies_two_live_replicas", "AC2/AC3",
                      "deployment-live-replicas-mismatch", replicas_two,
                      replicas_one)

    def enforcement_probe(self):
        """Real-traffic probe against a deny-all-selected listener.

        A target pod carrying the app labels (selected by the chart
        NetworkPolicy, which denies ingress) listens on 6420; a
        probe pod outside the selector retries the connection for
        ~2 minutes. Either outcome is recorded as observed: the
        gate passes enforcement only on a denied result.
        """
        probe_digest = self.phases["probeImageDigest"]
        image = f"registry:5000/hodei-boards/probe@{probe_digest}"
        manifest = f"""apiVersion: v1
kind: Pod
metadata:
  name: hdb337-target
  namespace: {NS}
  labels:
    app.kubernetes.io/name: hodei-boards
    app.kubernetes.io/instance: boards
spec:
  automountServiceAccountToken: false
  securityContext:
    runAsNonRoot: true
    runAsUser: 10001
    seccompProfile:
      type: RuntimeDefault
  containers:
  - name: target
    image: {image}
    imagePullPolicy: IfNotPresent
    command: ["python3", "-c", "import socket;s=socket.socket();s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1);s.bind(('0.0.0.0',6420));s.listen(5);\\nwhile 1:\\n c,_=s.accept();c.sendall(b'probe-ok');c.close()"]
    securityContext:
      allowPrivilegeEscalation: false
      capabilities:
        drop: ["ALL"]
      runAsNonRoot: true
      runAsUser: 10001
      readOnlyRootFilesystem: true
---
apiVersion: v1
kind: Pod
metadata:
  name: hdb337-probe
  namespace: {NS}
  labels:
    app: hdb337-probe
spec:
  automountServiceAccountToken: false
  securityContext:
    runAsNonRoot: true
    runAsUser: 10001
    seccompProfile:
      type: RuntimeDefault
  containers:
  - name: probe
    image: {image}
    imagePullPolicy: IfNotPresent
    command: ["python3", "-c", "import socket,sys,time\\nfor i in range(30):\\n try:\\n  s=socket.socket();s.settimeout(3);s.connect((sys.argv[1],6420));print('ALLOWED',s.recv(64));sys.exit(0)\\n except OSError as e:\\n  print('attempt',i,e);time.sleep(2)\\nprint('DENIED after retries')"]
    args: ["TARGET_IP"]
    securityContext:
      allowPrivilegeEscalation: false
      capabilities:
        drop: ["ALL"]
      runAsNonRoot: true
      runAsUser: 10001
      readOnlyRootFilesystem: true
"""
        path = self.work / "probe-pods.yaml"
        target_yaml = manifest.split("---\n")[0]
        path.write_text(target_yaml, encoding="utf-8")
        proc = self.kubectl("apply", "-f", str(path), timeout=120)
        if proc.returncode != 0:
            raise RuntimeError(f"target pod apply rc={proc.returncode}: "
                               f"{tail(proc.stderr)}")
        target_ip = ""
        for _ in range(40):
            got = self.kubectl("-n", NS, "get", "pod", "hdb337-target",
                               "-o", "jsonpath={.status.podIP}",
                               timeout=60, record=False)
            target_ip = (got.stdout or "").strip()
            phase = self.kubectl("-n", NS, "get", "pod", "hdb337-target",
                                 "-o", "jsonpath={.status.phase}",
                                 timeout=60, record=False)
            if target_ip and (phase.stdout or "").strip() == "Running":
                break
            time.sleep(3)
        probe_yaml = manifest.split("---\n", 1)[1] \
            .replace("TARGET_IP", target_ip)
        path.write_text(probe_yaml, encoding="utf-8")
        probe_started = datetime.now(timezone.utc)
        proc = self.kubectl("apply", "-f", str(path), timeout=120)
        if proc.returncode != 0:
            raise RuntimeError(f"probe pod apply rc={proc.returncode}: "
                               f"{tail(proc.stderr)}")
        logs = ""
        for _ in range(60):
            got = self.kubectl("-n", NS, "logs", "pod/hdb337-probe",
                               timeout=60, record=False)
            logs = (got.stdout or "") + (got.stderr or "")
            if "ALLOWED" in logs or "DENIED after retries" in logs:
                break
            time.sleep(3)
        result = "allowed" if "ALLOWED" in logs else (
            "denied" if "DENIED after retries" in logs
            else "inconclusive")
        if result == "inconclusive":
            pod_status = self.kubectl(
                "-n", NS, "get", "pod", "hdb337-probe", "hdb337-target",
                "-o", "wide", timeout=60, record=False)
            desc = self.kubectl("-n", NS, "describe", "pod",
                                "hdb337-probe", timeout=60, record=False)
            logs += (f" [diag pods rc={pod_status.returncode} "
                     f"{tail(pod_status.stdout, 250)}] "
                     f"[describe rc={desc.returncode} "
                     f"{tail(desc.stdout + desc.stderr, 600)}]")
        self.probe = {"result": result, "targetPodIP": target_ip,
                      "logsTail": tail(logs, 400)}
        self.record("networkpolicy_traffic_probe", "AC4",
                    "PASS" if result != "inconclusive" else "FAIL",
                    f"probe={result} targetIP={target_ip} (30 attempts, "
                    f"3s timeout each) logs={tail(logs, 400)}")
        probe_finished = datetime.now(timezone.utc)
        fmt = "%Y-%m-%dT%H:%M:%SZ"
        # Bound schema (goldfish dictamen): every field the gate
        # validates, generated here from the executed probe. The
        # file remains an operator attestation (declared limit).
        evidence_doc = {
            "result": result,
            "namespace": NS,
            "context": CONTEXT,
            "target": {"ip": target_ip, "pod": "hdb337-target"},
            "port": 6420,
            "source": {"pod": "hdb337-probe", "outsideSelector": True,
                       "labels": {"app": "hdb337-probe"}},
            "attempts": 30,
            "timeoutSecondsPerAttempt": 3,
            "startedAt": probe_started.strftime(fmt),
            "finishedAt": probe_finished.strftime(fmt),
            "detail": "real traffic probe from pod outside the "
                      "selector to deny-all-selected listener: "
                      f"{result} (attempts timed out={logs.count('timed out')}, "
                      f"refused={logs.count('refused')})",
        }
        self.probe["evidence"] = evidence_doc
        probe_evidence = self.work / "enforcement-evidence.json"
        probe_evidence.write_text(json.dumps(evidence_doc,
                                             indent=2) + "\n",
                                  encoding="utf-8")
        _snap, evidence = self.gather("probe")
        entry, _proc = self.gate(
            "probe", evidence,
            extra=["--networkpolicy-enforcement-evidence",
                   str(probe_evidence)])
        self.phases["gateWithProbe"] = entry
        # Gate behaviour by result (bound schema): denied ->
        # enforcement PASS; allowed -> hard FAIL in every mode.
        # Recorded from the gate's own codes, not assumed.
        enf_codes = (entry["notRunCodes"] or []) \
            + (entry["failedCodes"] or [])
        if result == "denied":
            behaving = "networkpolicy-enforcement-not-evidenced" \
                not in enf_codes \
                and "networkpolicy-enforcement-allowed" not in enf_codes \
                and "networkpolicy-enforcement-evidence-malformed" \
                not in enf_codes
        elif result == "allowed":
            behaving = "networkpolicy-enforcement-allowed" \
                in (entry["failedCodes"] or [])
        else:
            behaving = False
        self.record("gate_enforcement_after_probe", "AC4",
                    "PASS" if behaving else "FAIL",
                    f"probe={result}; gate verdict={entry['verdict']} "
                    f"notRun={entry['notRunCodes']} failed="
                    f"{entry['failedCodes']}")
        self.kubectl("-n", NS, "delete", "pod", "hdb337-target",
                     "hdb337-probe", "--ignore-not-found=true",
                     timeout=120)

    def cleanup(self):
        details = []
        if self.cluster_created:
            proc = self.run(["kind", "delete", "cluster", "--name",
                             CLUSTER], timeout=600)
            details.append(f"kind delete rc={proc.returncode}")
            listing = self.run(["kind", "get", "clusters"], timeout=60,
                               record=False)
            gone = CLUSTER not in (listing.stdout or "")
            details.append(f"cluster gone={gone}")
            self.record("cleanup_cluster", "AC1",
                        "PASS" if proc.returncode == 0 and gone
                        else "FAIL", "; ".join(details))
            self.cluster_created = not gone
        if self.registry_started:
            proc = self.run(["podman", "rm", "-f", REGISTRY_CONTAINER],
                            timeout=120)
            listing = self.run(["podman", "ps", "-a", "--format",
                                "{{.Names}}"], timeout=60, record=False)
            gone = REGISTRY_CONTAINER not in (listing.stdout or "")
            self.record("cleanup_registry", "AC1",
                        "PASS" if proc.returncode == 0 and gone
                        else "FAIL",
                        f"podman rm rc={proc.returncode} gone={gone}")
            self.registry_started = not gone
        for ref in self.push_refs:
            self.run(["podman", "rmi", "-f", ref], timeout=120)
        if self.source_image:
            self.run(["podman", "rmi", "-f",
                      f"127.0.0.1:{self.registry_port}"
                      "/hodei-boards/image:hdb337"], timeout=120,
                     record=False)

    def finish(self, error=None):
        receipt = {
            "task": "HDB-337",
            "builtAt": datetime.now(timezone.utc)
            .strftime("%Y-%m-%dT%H:%M:%SZ"),
            "chart": {"version": self.chart_version,
                      "digestPushed": self.chart_digest_pushed,
                      "digestRegistryHeader": self.chart_digest_header,
                      "manifestUrl": self.manifest_url},
            "image": {"digest": self.image_digest,
                      "sourceImage": self.source_image,
                      "repository": "registry:5000/hodei-boards/image"},
            "host": self.host,
            "phases": self.phases,
            "gatePositive": self.gate_positive_entry,
            "gateNegatives": self.gate_negatives,
            "enforcementProbe": self.probe,
            "checks": self.checks,
            "commands": self.commands,
            "error": str(error) if error else None,
        }
        out = self.evidence / "receipt.json"
        out.write_text(json.dumps(receipt, indent=2, sort_keys=True)
                       + "\n", encoding="utf-8")
        print(json.dumps({"receipt": str(out),
                          "checks": [(c["id"], c["status"])
                                     for c in self.checks],
                          "error": receipt["error"]}, indent=2))
        failed = [c for c in self.checks if c["status"] == "FAIL"]
        return 1 if (failed or error) else 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--evidence-dir",
                        default=str(Path(__file__).resolve().parent))
    parser.add_argument("--source-image",
                        default="localhost/hodei-boards:"
                                "hdb36-full-21373a90e747")
    args = parser.parse_args(argv)
    runner = Runner(args)
    error = None
    try:
        runner.host_probe()
        runner.kind_and_registry()
        runner.publish_artifacts()
        runner.install()
        runner.gate_positive()
        runner.negatives()
        runner.enforcement_probe()
    except Exception as exc:  # cleanup still records below
        error = exc
        runner.record("exercise_error", "AC1", "FAIL", str(exc))
    finally:
        try:
            runner.cleanup()
        except Exception as exc:  # noqa: BLE001 - recorded as FAIL
            error = error or exc
            runner.record("cleanup_error", "AC1", "FAIL", str(exc))
    return runner.finish(error)


if __name__ == "__main__":
    sys.exit(main())
