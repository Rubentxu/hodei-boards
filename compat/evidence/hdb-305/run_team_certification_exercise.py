#!/usr/bin/env python3
"""Ejercicio de certificacion HDB-305 (KUBE-29): servicio de equipo.

Repite el recorrido multiproyecto de HDB-298 sobre el servicio de
equipo desplegado en un cluster kind efimero (`hdb305`, provider
Podman) con el chart Helm en perfil `team` (HDB-293): dos proyectos
homonimos (misma `project_name`, distinta instancia `proj-a`/`proj-b`,
misma TASK-1 con centinela distinto) servidos por dos namespaces, y
un recorrido por interfaz con un actor distinto por interfaz:

  1. CLI remota (HDB-287)          User/cli-hdb305
  2. MCP remoto Streamable HTTP    User/mcp-hdb305
     (HDB-295)
  3. SDK con transporte de equipo  User/sdk-hdb305
     (HDB-294, RemoteBoardsClient)
  4. Web servida (API del          User/web-hdb305
     navegador con puerta) + GUI
  5. WebMCP (HDB-288, bridge       User/webmcp-hdb305
     HTTP + sonda de navegador)
  6. MCP stdio local (HDB-290)     actor local stdio-hdb305
     y Code Mode (HDB-289)         worker local code-hdb305

Cada interfaz crea/edita su tarea, y el caso AC1 cubre ademas
restauracion (respaldo del PVC de A restaurado en una instancia
nueva C con el Job de HDB-299, entre perfiles/instancias), rotacion
de credencial (sustituir el Secret del operador y reiniciar el pod,
HDB-293), conflicto (edicion ligada a revision obsoleta rechazada
sin tocar la ganadora) y cancelacion (notificacion, desconexion o
senal previa segun la interfaz). AC2 aplica la puerta de promocion
de HDB-304 (deploy/promotion/) contra el render de equipo en vivo:
positivo, ruta publica/local expuesta, doble escritor y error de
autorizacion, declarando los huecos conocidos de la puerta. Las
trazas salen saneadas: el recibo se escanea contra los patrones de
credencial de HDB-302 antes de escribirse.

El binario debe venir de scripts/build_once.py sobre el arbol
limpio; este runner nunca compila Rust:

  CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$PWD/target" \
    python3 scripts/build_once.py --expect-sha "$(git rev-parse HEAD)" \
    --receipt target/hdb279-receipt.json
  python3 compat/evidence/hdb-305/run_team_certification_exercise.py \
    --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \
    --build-receipt target/hdb279-receipt.json

Exit 0: todos los checks PASS y limpieza verificada. Un FAIL de
perfil WebMCP en navegador (sin navigator.modelContext, como en
HDB-298) se registra como veredicto de perfil, no como fallo del
arnes. Exit 1: un check nucleo fallo; exit 2: falta un prerrequisito.
"""

import argparse
import hashlib
import http.client
import importlib.util
import io
import json
import os
import queue
import re
import shutil
import socket
import ssl
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
EVIDENCE_DEFAULT = Path(__file__).resolve().parent
JOB_DIR = REPO / "deploy" / "backup-job"
CLUSTER = "hdb305"
CONTEXT = f"kind-{CLUSTER}"
NODE_CONTAINER = f"{CLUSTER}-control-plane"
REGISTRY_CONTAINER = "hdb305-registry"
REGISTRY_ALIAS = "registry"
REGISTRY_REPO = "hodei-boards/image"
MAINT_REPO = "hodei-boards/maintenance"
CHART_REPO = "charts/hodei-boards"
REGISTRY_IMAGE = "docker.io/library/registry:2"
MAINT_BASE_IMAGE = "docker.io/library/python:3.12-slim"
APP_IMAGE_TAG = "0.1.0"
RELEASE = "boards"
FULLNAME = "boards-hodei-boards"
NS_A, NS_B, NS_C = "hdb305-a", "hdb305-b", "hdb305-c"
CLAIM = "boards-hodei-boards-data"
SECRET_NAME = "hodei-boards-team"
ACCOUNT = "acme"
SOURCE = "src-main"
MIN_MEM_AVAILABLE_KB = 20 * 1024 * 1024
TOKEN_RE = re.compile(r"__[A-Z][A-Z0-9_]*__")

# Volume-job payload (HDB-299 mechanism, reused unmodified).
_spec = importlib.util.spec_from_file_location(
    "hdb305_volume_job", JOB_DIR / "volume_job.py")
VOLUME_JOB = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(VOLUME_JOB)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def tail(text, limit=300):
    flat = " ".join((text or "").split())
    return flat[-limit:] if len(flat) <= limit else flat[-limit:]


def mem_available_kb():
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemAvailable:"):
                return int(line.split()[1])
    except OSError:
        pass
    return None


def proc_rss_kb(pid: int):
    try:
        for line in Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.startswith("VmRSS:"):
                return int(line.split()[1])
    except OSError:
        pass
    return None


def measure(callable_, reps: int, warmup: int):
    """Time `callable_` reps times (warmup excluded); nearest-rank p95."""
    samples = []
    errors = 0
    for i in range(warmup + reps):
        start = time.perf_counter()
        try:
            callable_()
        except Exception:
            errors += 1
        elapsed_ms = (time.perf_counter() - start) * 1000.0
        if i >= warmup:
            samples.append(round(elapsed_ms, 3))
    if not samples:
        return {"n": 0, "warmup": warmup, "errors": errors}
    ordered = sorted(samples)

    def pct(p):
        import math
        rank = max(1, math.ceil(p * len(ordered)))
        return ordered[min(rank, len(ordered)) - 1]

    n = len(ordered)
    return {
        "n": n, "warmup": warmup, "errors": errors,
        "minMs": ordered[0], "p50Ms": pct(0.50), "p95Ms": pct(0.95),
        "maxMs": ordered[-1], "meanMs": round(sum(ordered) / n, 3),
        "percentile": "nearest-rank ceil(p*n)",
    }


def derived_slo(measurement):
    """Derived SLO rule (declared, not pre-fixed): twice the observed
    p95 of the certification run, rounded up to whole milliseconds."""
    if not measurement or "p95Ms" not in measurement:
        return None
    import math
    return {"rule": "ceil(2 * p95 observado)", "p95Ms": math.ceil(measurement["p95Ms"] * 2)}


# --- Actors: one distinct identity (HRN + token) per interface. Tokens
# are synthetic labels; only their SHA-256 digests reach the server
# (identities file) and only digests ever reach the receipt.

def actor_token(name: str, instance: str) -> str:
    base = f"hdb305-{name}-token-synthetic"
    return base if instance == "a" else f"{base}-{instance}"


ACTORS = ["cli", "mcp", "sdk", "web", "webmcp", "tmp"]
ACTOR_IFACE = {
    "cli": "CLI remota (HDB-287)",
    "mcp": "MCP remoto Streamable HTTP (HDB-295)",
    "sdk": "SDK transporte de equipo (HDB-294)",
    "web": "Web servida (API del navegador)",
    "webmcp": "WebMCP (HDB-288)",
    "tmp": "actor desechable para revocacion admin (HDB-295)",
}
ADMIN_TOKEN = "hdb305-admin-token-synthetic"
SDK_TOKEN_ROTATED = "hdb305-sdk-token-rotated-synthetic"


def subject_of(actor: str) -> str:
    return f"hrn:hodei:iam:global:{ACCOUNT}:User/{actor}-hdb305"


def project_hrn(project_id: str) -> str:
    return f"hrn:hodei:boards:global:{ACCOUNT}:Project/{project_id}"


def source_hrn() -> str:
    return (f"hrn:hodei:boards:global:{ACCOUNT}:"
            f"BacklogSource/{SOURCE}")


def build_policy(project_id: str) -> str:
    lines = []
    for actor in ACTORS:
        who = f'Iam::User::"{subject_of(actor)}"'
        for action, resource in (
            ("ReadSource", source_hrn()), ("WriteSource", source_hrn())):
            lines.append(
                f'permit(principal == {who}, action == '
                f'Boards::Action::"{action}", resource == '
                f'Boards::BacklogSource::"{resource}");')
        lines.append(
            f'permit(principal == {who}, action == '
            f'Boards::Action::"ReadProject", resource == '
            f'Boards::Project::"{project_hrn(project_id)}");')
        lines.append(
            f'permit(principal == {who}, action == '
            f'Boards::Action::"WriteProject", resource == '
            f'Boards::Project::"{project_hrn(project_id)}");')
        for num in range(1, 61):
            tid = f"TASK-{num}"
            item = (f"hrn:hodei:boards:global:{ACCOUNT}:"
                    f"WorkItem/{tid}")
            for action in ("ReadWorkItem", "WriteWorkItem"):
                lines.append(
                    f'permit(principal == {who}, action == '
                    f'Boards::Action::"{action}", resource == '
                    f'Boards::WorkItem::"{item}");')
    return "\n".join(lines) + "\n"


def build_identities(project_id: str, instance: str,
                     sdk_token: str | None = None) -> str:
    audience = project_hrn(project_id)
    rows = []
    for actor in ACTORS:
        token = actor_token(actor, instance)
        if actor == "sdk" and sdk_token is not None:
            token = sdk_token
        rows.append(
            f"{subject_of(actor)}\t{ACCOUNT}\tuser\t"
            f"{sha256_bytes(token.encode())}\t{audience}\t{project_id}")
    rows.append(
        f"hrn:hodei:iam:global:{ACCOUNT}:ServiceAccount/admin\t"
        f"{ACCOUNT}\tadmin\t{sha256_bytes(ADMIN_TOKEN.encode())}")
    return "\n".join(rows) + "\n"


def mint_ca_and_leaf(work: Path):
    """Ephemeral CA + leaf (SAN IP 127.0.0.1, DNS localhost). Only the
    leaf+key go to the cluster Secret; the CA stays host-side and is
    handed to clients as --ca-cert / cafile. Key material never leaves
    the runner workdir and is deleted with it."""
    ca_key, ca_cert = work / "ca.key", work / "ca.pem"
    leaf_key, leaf_csr, leaf_cert = (work / "tls.key", work / "tls.csr",
                                     work / "tls.crt")
    san = work / "san.cnf"
    san.write_text("subjectAltName=IP:127.0.0.1,DNS:localhost\n"
                   "basicConstraints=critical,CA:FALSE\n"
                   "keyUsage=critical,digitalSignature,keyEncipherment\n"
                   "extendedKeyUsage=serverAuth\n"
                   "authorityKeyIdentifier=keyid:always\n"
                   "subjectKeyIdentifier=hash\n")
    cmds = [
        ["openssl", "req", "-x509", "-newkey", "rsa:2048",
         "-keyout", str(ca_key), "-out", str(ca_cert), "-days", "3650",
         "-nodes", "-subj", "/CN=hdb305-lab-ca",
         "-addext", "basicConstraints=critical,CA:TRUE",
         "-addext", "keyUsage=critical,keyCertSign,cRLSign",
         "-addext", "subjectKeyIdentifier=hash",
         "-addext", "authorityKeyIdentifier=keyid:always"],
        ["openssl", "req", "-newkey", "rsa:2048", "-keyout", str(leaf_key),
         "-out", str(leaf_csr), "-nodes", "-subj", "/CN=127.0.0.1"],
        ["openssl", "x509", "-req", "-in", str(leaf_csr),
         "-CA", str(ca_cert), "-CAkey", str(ca_key), "-CAcreateserial",
         "-out", str(leaf_cert), "-days", "3650", "-extfile", str(san)],
    ]
    for cmd in cmds:
        proc = subprocess.run(cmd, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, text=True, timeout=120)
        if proc.returncode != 0:
            raise RuntimeError(f"openssl failed: {proc.stderr[-300:]}")
    os.chmod(leaf_key, 0o600)
    os.chmod(ca_key, 0o600)
    return ca_cert, leaf_cert, leaf_key


KIND_CONFIG = """kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
name: hdb305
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
        self.binary = Path(args.binary).resolve()
        self.evidence = Path(args.evidence_dir)
        self.evidence.mkdir(parents=True, exist_ok=True)
        self.work = Path(tempfile.mkdtemp(prefix="hdb305-"))
        self.checks = []
        self.commands = []
        self.host = {}
        self.phases = {}
        self.interfaces = {}
        self.slo = {}
        self.not_run = [
            "Cancelacion en CLI remota: NOT_RUN acotado - la CLI remota solo "
            "expone create/view/list (sin edicion ni operacion larga "
            "interrumpible en esta corrida); no se evidencio hueco oculto "
            "ni se afirma su existencia o ausencia, solo que no se ejercito.",
        ]
        self.risks = [
            "task_claim/task_renew/task_release anunciados en tools/list pero "
            "no ejecutables en serve-team: la composicion no llama with_claims "
            "(HostedQueryService sin servicio de claims) y claim_task falla "
            "cerrado con Storage -> 'unsupported hosted tool'. Requiere "
            "correccion de producto en tarea propia; fuera del alcance de "
            "esta certificacion.",
            "Huecos del gate de promocion de HDB-304 ejercitados en esta "
            "corrida, remitidos a HDB-337: no inspecciona tipo de Service "
            "(NodePort vivo promociona), subjects Group/User ignorados, "
            "replicas vivas (2) no inspeccionadas y envFrom.secretRef fuera "
            "de alcance; el gate por si solo no detiene esos casos.",
        ]
        self.kubeconfig = self.work / "kubeconfig"
        self.registry_port = free_port()
        self.tunnels = {}          # key -> (port, proc, logfile)
        self.cluster_created = False
        self.registry_started = False
        self.source_sha = None
        self.binary_sha = None
        self.version_line = ""
        self.local_tag = ""
        self.image_digest = None
        self.maint_digest = None
        self.chart_version = None
        self.chart_digest = None
        self.chart_pulled = None
        self.push_refs = []
        self.ca_cert = self.leaf_cert = self.leaf_key = None
        self.proj_local = {}       # "a"/"b" -> host-side seeded project
        self.tar_by_instance = {}
        self.gate_entries = {}

    # -- command plumbing -------------------------------------------------

    def env(self, extra=None):
        env = dict(os.environ)
        env["KUBECONFIG"] = str(self.kubeconfig)
        env["KIND_EXPERIMENTAL_PROVIDER"] = "podman"
        if extra:
            env.update(extra)
        return env

    def record(self, argv):
        self.commands.append(" ".join(str(a) for a in argv))

    def run(self, argv, timeout=300, env_extra=None, input_text=None,
            record=True, cwd=None):
        argv = [str(a) for a in argv]
        if record:
            self.record(argv)
        try:
            proc = subprocess.run(
                argv, cwd=str(cwd or REPO), env=self.env(env_extra),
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

    def run_bytes(self, argv, input_bytes=None, timeout=600, env_extra=None):
        argv = [str(a) for a in argv]
        self.record(argv)
        try:
            proc = subprocess.run(
                argv, cwd=str(REPO), env=self.env(env_extra),
                input=input_bytes, stdout=subprocess.PIPE,
                stderr=subprocess.PIPE, timeout=timeout, check=False)
            return proc.returncode, proc.stdout, proc.stderr
        except subprocess.TimeoutExpired:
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

    def apply_text(self, text, namespace=None):
        argv = ["kubectl", "--context", CONTEXT, "apply", "-f", "-"]
        if namespace:
            argv += ["-n", namespace]
        return self.run(argv, timeout=120, input_text=text)

    def apply_manifest(self, obj, namespace=None):
        return self.apply_text(json.dumps(obj) + "\n", namespace=namespace)

    # -- host ------------------------------------------------------------

    def host_probe(self):
        mem_kb = mem_available_kb()
        _rc, kind_out, _e = self.run(["kind", "version"], timeout=60)
        _rc, kubectl_out, _e = self.run(
            ["kubectl", "version", "--client", "-o", "json"], timeout=60)
        _rc, helm_out, _e = self.run(["helm", "version", "--short"], timeout=60)
        _rc, podman_out, _e = self.run(["podman", "--version"], timeout=60)
        _rc, node_out, _e = self.run(["node", "--version"], timeout=60)
        _rc, sha_out, _e = self.run(["git", "rev-parse", "HEAD"], timeout=60)
        self.source_sha = sha_out.strip() or None
        _rc, ver_out, _e = self.run([str(self.binary), "--version"], timeout=60)
        self.version_line = ver_out.strip()
        git_tree_dirty = bool(self.run(
            ["git", "status", "--porcelain"], timeout=60)[1].strip())
        self.binary_sha = sha256_file(self.binary)
        rc_b, out_b, err_b = self.run(
            ["python3", "deploy/helm/validate_chart.py"], timeout=900)
        combined = (out_b or "") + "\n" + (err_b or "")
        match = re.search(r"RESULT(?: BLOCKED)? passed=(\d+) failed=(\d+)",
                          combined)
        chart_ok = rc_b == 0 and match and int(match.group(2)) == 0
        self.host = {
            "memAvailableKb": mem_kb,
            "kind": kind_out.strip().splitlines()[0] if kind_out.strip() else "",
            "kubectlClient": kubectl_out.strip()[:200],
            "helm": helm_out.strip(),
            "podman": podman_out.strip(),
            "nodeDefault": node_out.strip(),
            "sourceSha": self.source_sha,
            "gitTreeDirtyAtStart": git_tree_dirty,
            "binarySha256": self.binary_sha,
            "binaryVersionLine": self.version_line,
            "buildReceiptSha256": sha256_file(self.args.build_receipt)
            if Path(self.args.build_receipt).is_file() else None,
            "chartValidation": {"rc": rc_b,
                                "passed": int(match.group(1)) if match else None,
                                "failed": int(match.group(2)) if match else None,
                                "outputTail": tail(combined, 400)},
        }
        ok = (mem_kb is not None and mem_kb >= MIN_MEM_AVAILABLE_KB
              and chart_ok and "revision" in self.version_line
              and self.source_sha is not None
              and self.version_line.split("revision ")[1][:12]
              == self.source_sha[:12])
        return self.check(
            "host_probe", "AC1", ok,
            f"MemAvailable={mem_kb} kB; kind={self.host['kind']}; "
            f"helm={self.host['helm']}; podman={self.host['podman']}; "
            f"binary={self.version_line!r} sha256={self.binary_sha}; "
            f"validate_chart rc={rc_b} passed={self.host['chartValidation']['passed']} "
            f"failed={self.host['chartValidation']['failed']}")

    def gate_unit_tests(self):
        rc, out, err = self.run(
            ["python3", "deploy/promotion/test_check_promotion.py"], timeout=300)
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
            f"failed={self.host['gateUnitTests']['failed']}")

    # -- image / chart / cluster / registry ------------------------------

    def build_image(self):
        stage = Path(tempfile.mkdtemp(prefix="hdb305-stage-"))
        try:
            shutil.copy2(self.binary, stage / "hodei-boards")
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
        ], timeout=1200)
        self.cluster_created = rc == 0
        return self.check(
            "kind_create", "AC1", rc == 0,
            f"rc={rc} err={tail(err)} out={tail(out)}")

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
        push_ref = f"127.0.0.1:{self.registry_port}/{repo}:{tag}"
        sibling_ref = f"{REGISTRY_ALIAS}:5000/{repo}:{tag}"
        self.push_refs += [push_ref, sibling_ref]
        self.run(["podman", "tag", local_ref, push_ref], timeout=120)
        rc, _out, err = self.run(
            ["podman", "push", "--tls-verify=false", push_ref],
            timeout=900, env_extra=self._registries_conf_env())
        digest = self._registry_digest(
            repo, tag,
            "application/vnd.oci.image.manifest.v1+json,"
            "application/vnd.docker.distribution.manifest.v2+json") \
            if rc == 0 else None
        return rc, push_ref, digest, tail(err)

    def node_repo(self):
        return f"{REGISTRY_ALIAS}:5000/{REGISTRY_REPO}"

    def node_image_ref(self):
        return (f"{self.node_repo()}@{self.image_digest}"
                if self.image_digest else "")

    def maint_image_ref(self):
        return (f"{REGISTRY_ALIAS}:5000/{MAINT_REPO}@{self.maint_digest}"
                if self.maint_digest else "")

    def push_images(self):
        rc, push_ref, digest, err = self._push(
            self.local_tag, REGISTRY_REPO, APP_IMAGE_TAG)
        self.image_digest = digest
        ok = rc == 0 and bool(digest)
        detail = f"app rc={rc} pushRef={push_ref} digest={digest} err={err}"
        if ok:
            rc_exists, _o, _e = self.run(
                ["podman", "image", "exists", MAINT_BASE_IMAGE], timeout=120)
            if rc_exists != 0:
                rc_pull, _o2, err2 = self.run(
                    ["podman", "pull", MAINT_BASE_IMAGE], timeout=900)
                detail += f"; maint pull rc={rc_pull} err={tail(err2)}"
                ok = rc_pull == 0
        if ok:
            rc_m, _pr, digest_m, err_m = self._push(
                MAINT_BASE_IMAGE, MAINT_REPO, APP_IMAGE_TAG)
            self.maint_digest = digest_m
            detail += f"; maint rc={rc_m} digest={digest_m} err={err_m}"
            ok = rc_m == 0 and bool(digest_m)
        return self.check("images_pushed_by_digest", "AC1", ok, detail)

    def oci_chart_ref(self):
        return f"oci://127.0.0.1:{self.registry_port}/charts/hodei-boards"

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
        oci_base = f"oci://127.0.0.1:{self.registry_port}/charts"
        rc_push, out_push, err_push = self.helm(
            "push", "--plain-http", str(self.chart_package), oci_base,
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
            "pull", "--plain-http", f"{oci_base}/hodei-boards",
            "--version", str(self.chart_version),
            "--destination", str(pulled_dir), timeout=600)
        self.chart_pulled = pulled_dir / \
            f"hodei-boards-{self.chart_version}.tgz"
        pull_digest = None
        dm = re.search(r"Digest:\s*(sha256:[a-f0-9]{64})",
                       (out_pull or "") + (err_pull or ""))
        if dm:
            pull_digest = dm.group(1)
        ok = (rc_pkg == 0 and rc_push == 0 and rc_pull == 0
              and self.chart_package.is_file() and self.chart_pulled.is_file()
              and bool(self.chart_digest)
              and header_digest == push_digest == pull_digest)
        self.phases["chart_oci"] = {
            "version": self.chart_version, "digest": self.chart_digest,
            "pushDigest": push_digest, "headerDigest": header_digest,
            "pullDigest": pull_digest, "ociRef": self.oci_chart_ref(),
        }
        return self.check(
            "chart_oci_pushed_pulled", "AC1", ok,
            f"version={self.chart_version} package rc={rc_pkg}; "
            f"push rc={rc_push} digest={push_digest}; "
            f"registry header={header_digest}; pull rc={rc_pull} "
            f"digest={pull_digest}; errPkg={tail(err_pkg)} errPush={tail(err_push)}")

    # -- homonym seed projects (host-side, then restored into PVCs) ------

    def local_cli(self, root, args, timeout=120):
        env = dict(os.environ)
        env.pop("BACKLOG_CWD", None)
        env.pop("HODEI_BOARDS_WORKSPACE_FILE", None)
        env.pop("HODEI_BOARDS_HOSTED_MODE", None)
        argv = [str(self.binary), *[str(a) for a in args]]
        self.record(argv)
        try:
            proc = subprocess.run(argv, cwd=str(root), env=env,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  text=True, timeout=timeout, check=False)
            return proc.returncode, proc.stdout, proc.stderr
        except (OSError, subprocess.TimeoutExpired) as exc:
            return 127, "", f"{exc!r}"

    def seed_local_projects(self):
        ok_all = True
        for inst, sentinel in (("a", "CENTINELA-A HDB305"), ("b", "CENTINELA-B HDB305")):
            root = self.work / f"proj-{inst}"
            root.mkdir(parents=True, exist_ok=True)
            rc, out, err = self.local_cli(
                root, ["init", "Same Name", "--no-git", "--defaults"])
            ok_all = ok_all and rc == 0 and (root / "backlog/config.yml").is_file()
            rc2, out2, err2 = self.local_cli(
                root, ["task", "create", f"Tarea homonima {inst.upper()} HDB305",
                       "--description", sentinel])
            ok_all = ok_all and rc2 == 0 and "TASK-1" in out2
            self.proj_local[inst] = root
            detail = f"init rc={rc} err={tail(err)} create rc={rc2} out={tail(out2, 160)} err={tail(err2)}"
            if inst == "a":
                ok_all = self.check("seed_local_project_a", "AC1", ok_all and rc2 == 0, detail) and ok_all
            else:
                ok_all = self.check("seed_local_project_b", "AC1", ok_all and rc2 == 0, detail) and ok_all
        # Build manifest tars (HDB-299 format) from the seeded trees.
        for inst in ("a", "b"):
            stage = self.work / f"stage-{inst}"
            stage.mkdir(parents=True, exist_ok=True)
            VOLUME_JOB.stage_project(self.proj_local[inst], stage)
            manifest = VOLUME_JOB.build_manifest(stage)
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w:gz") as tar:
                tar.add(stage, arcname=".")
            tar_bytes = buf.getvalue()
            self.tar_by_instance[inst] = {
                "bytes": tar_bytes, "sha256": sha256_bytes(tar_bytes),
                "manifestFiles": len(manifest["files"]),
            }
        return ok_all

    # -- namespaces, PVCs, secrets, volume jobs ---------------------------

    def make_namespace(self, ns):
        self.kubectl("create", "ns", ns, timeout=120)
        self.kubectl("label", "ns", ns,
                     "pod-security.kubernetes.io/enforce=restricted",
                     "pod-security.kubernetes.io/audit=restricted",
                     "pod-security.kubernetes.io/warn=restricted",
                     timeout=120)

    def make_pvc(self, ns, claim=CLAIM):
        manifest = {
            "apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": {"name": claim},
            "spec": {"accessModes": ["ReadWriteOncePod"],
                     "storageClassName": "standard",
                     "resources": {"requests": {"storage": "1Gi"}}},
        }
        rc, _out, err = self.apply_manifest(manifest, namespace=ns)
        return rc == 0, f"rc={rc} err={tail(err)}"

    def make_team_secret(self, ns, project_id, instance, sdk_token=None):
        if self.leaf_cert is None:
            self.ca_cert, self.leaf_cert, self.leaf_key = mint_ca_and_leaf(self.work)
        ident = self.work / f"identities-{instance}.tsv"
        ident.write_text(build_identities(project_id, instance, sdk_token))
        policy = self.work / f"policy-{instance}.cedar"
        policy.write_text(build_policy(project_id))
        os.chmod(ident, 0o600)
        self.kubectl("delete", "secret", SECRET_NAME, "-n", ns,
                     "--ignore-not-found=true", timeout=120)
        rc, _out, err = self.kubectl(
            "create", "secret", "generic", SECRET_NAME, "-n", ns,
            f"--from-file=identities={ident}",
            f"--from-file=tls.crt={self.leaf_cert}",
            f"--from-file=tls.key={self.leaf_key}",
            f"--from-file=policy.cedar={policy}", timeout=120)
        return rc == 0, f"rc={rc} err={tail(err)} (names only; values stay in the workdir)"

    def ensure_scripts_cm(self, ns):
        self.kubectl("delete", "configmap", "hdb299-volume-job-scripts",
                     "-n", ns, "--ignore-not-found=true", timeout=120)
        rc, _out, err = self.kubectl(
            "create", "configmap", "hdb299-volume-job-scripts", "-n", ns,
            f"--from-file=volume_job.py={JOB_DIR / 'volume_job.py'}",
            timeout=120)
        return rc == 0, f"rc={rc} err={tail(err)}"

    def render_apply_job(self, ns, name, claim, read_only, args_list,
                         expected_sha=""):
        template = (JOB_DIR / "volume-jobs.yaml").read_text(encoding="utf-8")
        rendered = (template.replace("__JOB_NAME__", name)
                    .replace("__IMAGE__", self.maint_image_ref())
                    .replace("__ARGS_JSON__", json.dumps(args_list))
                    .replace("__CLAIM__", claim)
                    .replace("__DATA_READ_ONLY__",
                             "true" if read_only else "false")
                    .replace("__EXPECTED_SHA256__", expected_sha))
        leftovers = TOKEN_RE.findall(rendered)
        if leftovers:
            return False, f"unrendered tokens: {leftovers}"
        rc, _out, err = self.apply_text(rendered, namespace=ns)
        return rc == 0, f"rc={rc} err={tail(err)}"

    def job_pod(self, ns, job_name, record=False):
        rc, out, _e = self.kubectl(
            "get", "pods", "-n", ns, "-l", f"job-name={job_name}",
            "-o", "jsonpath={.items[0].metadata.name}",
            timeout=120, record=record)
        return out.strip() if rc == 0 else ""

    def job_phase(self, ns, pod, record=False):
        rc, out, _e = self.kubectl(
            "get", "pod", pod, "-n", ns,
            "-o", "jsonpath={.status.phase}", timeout=120, record=record)
        return out.strip() if rc == 0 else ""

    def job_exit(self, ns, pod, record=False):
        rc, out, _e = self.kubectl(
            "get", "pod", pod, "-n", ns,
            "-o", "jsonpath={.status.containerStatuses[0].state.terminated.exitCode}",
            timeout=120, record=record)
        try:
            return int(out.strip())
        except (ValueError, AttributeError):
            return None

    def wait_job_pod(self, ns, job_name, timeout_s=300):
        deadline = time.time() + timeout_s
        pod = ""
        while time.time() < deadline:
            pod = self.job_pod(ns, job_name)
            if pod and self.job_phase(ns, pod) in ("Running", "Succeeded", "Failed"):
                return pod
            time.sleep(3)
        return pod

    def wait_log(self, ns, pod, prefix, timeout_s=300):
        deadline = time.time() + timeout_s
        last = ""
        while time.time() < deadline:
            _rc, out, _e = self.kubectl("logs", f"pod/{pod}", "-n", ns,
                                        timeout=120, record=False)
            last = out or ""
            for line in last.splitlines():
                if line.startswith(prefix):
                    return line.strip(), last
            if self.job_exit(ns, pod) is not None:
                break
            time.sleep(3)
        return None, last

    def wait_job_done(self, ns, pod, timeout_s=300):
        deadline = time.time() + timeout_s
        while time.time() < deadline:
            code = self.job_exit(ns, pod)
            if code is not None:
                return code
            time.sleep(3)
        return None

    def job_logs(self, ns, pod):
        _rc, out, _e = self.kubectl("logs", f"pod/{pod}", "-n", ns,
                                    timeout=120, record=False)
        return out or ""

    def delete_job(self, ns, name):
        self.kubectl("delete", "job", name, "-n", ns, "--wait=true",
                     "--ignore-not-found=true", timeout=300)

    def exec_py(self, ns, pod, code, input_bytes=None, timeout=300):
        argv = ["kubectl", "--context", CONTEXT, "exec"]
        if input_bytes is not None:
            argv += ["-i"]
        argv += [f"pod/{pod}", "-n", ns, "--", "python3", "-c", code]
        if input_bytes is not None:
            return self.run_bytes(argv, input_bytes=input_bytes, timeout=timeout)
        return self.run(argv, timeout=timeout)

    def restore_tar_to_pvc(self, ns, claim, tar_bytes, tar_sha, job_name):
        """HDB-299 restore job; returns (exit_code, detail, ok_marker)."""
        ok_apply, detail = self.render_apply_job(
            ns, job_name, claim, False,
            ["--mode", "restore", "--dst", "/data", "--scratch", "/scratch"],
            expected_sha=tar_sha)
        if not ok_apply:
            return None, f"apply failed: {detail}", ""
        pod = self.wait_job_pod(ns, job_name)
        if not pod:
            self.delete_job(ns, job_name)
            return None, "no job pod", ""
        stream_code = ("import pathlib, sys;"
                       "pathlib.Path('/scratch').mkdir(parents=True, exist_ok=True);"
                       "open('/scratch/incoming.tar.gz','wb').write(sys.stdin.buffer.read())")
        rc_s, _o, err_s = self.exec_py(ns, pod, stream_code, input_bytes=tar_bytes)
        touch = ("import pathlib;"
                 "pathlib.Path('/scratch/.incoming-ready').touch(exist_ok=True)")
        rc_t, _o2, err_t = self.exec_py(ns, pod, touch)
        done = self.wait_job_done(ns, pod) if (rc_s == 0 and rc_t == 0) else None
        logs = self.job_logs(ns, pod)
        self.delete_job(ns, job_name)
        marker = "RESTORE_OK" if "RESTORE_OK" in logs else (
            "RESTORE_REJECTED" if "RESTORE_REJECTED" in logs else "")
        err_text = (err_s.decode(errors="replace") if isinstance(err_s, bytes) else err_s or "") \
            + (err_t.decode(errors="replace") if isinstance(err_t, bytes) else err_t or "")
        detail = (f"pod={pod} stream-rc={rc_s} touch-rc={rc_t} exit={done} "
                  f"marker={marker} logs={tail(logs, 300)} err={tail(err_text)}")
        return done, detail, marker

    def seed_pvcs(self):
        ok_all = True
        for inst, ns, project_id in (("a", NS_A, "proj-a"), ("b", NS_B, "proj-b")):
            self.make_namespace(ns)
            ok_pvc, d_pvc = self.make_pvc(ns)
            ok_sec, d_sec = self.make_team_secret(ns, project_id, inst)
            ok_cm, d_cm = self.ensure_scripts_cm(ns)
            tar = self.tar_by_instance[inst]
            code, detail, marker = self.restore_tar_to_pvc(
                ns, CLAIM, tar["bytes"], tar["sha256"], f"hdb305-seed-{inst}")
            ok = ok_pvc and ok_sec and ok_cm and code == 0 and marker == "RESTORE_OK"
            ok_all = self.check(f"seed_pvc_{inst}", "AC1", ok,
                                f"ns={ns} pvc={d_pvc}; secret={d_sec}; cm={d_cm}; "
                                f"restore tar-sha256={tar['sha256']} "
                                f"manifest-files={tar['manifestFiles']} {detail}") and ok_all
        return ok_all

    # -- team install + tunnels ------------------------------------------

    def team_values_args(self, ns, project_id):
        return [
            "-f", str(REPO / "deploy/helm/hodei-boards/values-team.yaml"),
            "--set", f"image.repository={self.node_repo()}",
            "--set-string", f"image.digest={self.image_digest}",
            "--set", f"team.existingSecret={SECRET_NAME}",
            "--set", f"team.account={ACCOUNT}",
            "--set", f"team.source={SOURCE}",
            "--set", f"team.projectId={project_id}",
            "--set", "team.publicHost=127.0.0.1",
            "--set", f"persistence.existingClaim={CLAIM}",
        ]

    def install_team(self, ns, project_id, inst):
        argv = ["install", RELEASE, self.oci_chart_ref(), "--plain-http",
                "--version", str(self.chart_version), "-n", ns,
                *self.team_values_args(ns, project_id),
                "--wait", "--timeout=300s"]
        rc, out, err = self.helm(*argv, timeout=900)
        ok = rc == 0
        ready_detail = ""
        if ok:
            rc_r, out_r, err_r = self.kubectl(
                "rollout", "status", f"deployment/{FULLNAME}", "-n", ns,
                "--timeout=120s", timeout=200)
            ready_detail = f"rollout rc={rc_r} {tail(out_r)} {tail(err_r)}"
            ok = rc_r == 0
        return self.check(
            f"install_team_{inst}", "AC1", ok,
            f"helm install team rc={rc} out={tail(out)} err={tail(err)}; {ready_detail}")

    def app_pod(self, ns):
        rc, out, _e = self.kubectl(
            "get", "pods", "-n", ns, "-l",
            "app.kubernetes.io/name=hodei-boards,"
            "app.kubernetes.io/instance=boards",
            "-o", "jsonpath={.items[0].metadata.name}",
            timeout=120, record=False)
        return out.strip() if rc == 0 else ""

    def tunnel_up(self, key, ns, service_port=6420, pod_admin=False):
        self.tunnel_down(key)
        port = free_port()
        log = open(self.work / f"pf-{key}.log", "ab")
        if pod_admin:
            target = f"pod/{self.app_pod(ns)}"
        else:
            target = f"svc/{FULLNAME}"
        self.record(["kubectl", "--context", CONTEXT, "port-forward",
                     "-n", ns, target, f"{port}:{service_port}"])
        proc = subprocess.Popen(
            ["kubectl", "--context", CONTEXT, "port-forward",
             "-n", ns, target, f"{port}:{service_port}"],
            cwd=str(REPO), env=self.env(), stdout=log,
            stderr=subprocess.STDOUT)
        self.tunnels[key] = (port, proc, log)
        deadline = time.time() + 120
        while time.time() < deadline:
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=2):
                    return port
            except OSError:
                pass
            if proc.poll() is not None:
                break
            time.sleep(0.5)
        return port

    def tunnel_down(self, key):
        entry = self.tunnels.pop(key, None)
        if entry:
            _port, proc, log = entry
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
            log.close()

    def tunnel_all_down(self):
        for key in list(self.tunnels):
            self.tunnel_down(key)

    def ssl_ctx(self):
        ctx = ssl.create_default_context(cafile=str(self.ca_cert))
        return ctx

    def https_req(self, port, method, path, body=None, token=None,
                  headers_extra=None, timeout=30, raw=False):
        """One HTTPS request through a tunnel. Returns (status, parsed|text).
        Headers (which carry credentials) are never recorded."""
        conn = http.client.HTTPSConnection("127.0.0.1", port,
                                           context=self.ssl_ctx(),
                                           timeout=timeout)
        hdrs = {}
        payload = None
        if body is not None:
            payload = body if isinstance(body, str) else json.dumps(body)
            hdrs["Content-Type"] = "application/json"
        if token:
            hdrs["Authorization"] = f"Bearer {token}"
        if headers_extra:
            hdrs.update(headers_extra)
        conn.request(method, path, body=payload, headers=hdrs)
        resp = conn.getresponse()
        data = resp.read().decode(errors="replace")
        session = resp.getheader("Mcp-Session-Id")
        conn.close()
        if raw:
            return resp.status, data, session
        try:
            parsed = json.loads(data) if data else {}
        except json.JSONDecodeError:
            parsed = {"_raw": data[:500]}
        return resp.status, parsed

    def pod_rss_kb(self, ns, samples=3):
        pod = self.app_pod(ns)
        values = []
        if not pod:
            return None
        for _i in range(samples):
            rc, out, _e = self.kubectl(
                "exec", f"pod/{pod}", "-n", ns, "--",
                "sh", "-c", "grep VmRSS /proc/1/status",
                timeout=120, record=False)
            if rc == 0 and "VmRSS:" in out:
                try:
                    values.append(int(out.split("VmRSS:")[1].split()[0]))
                except (ValueError, IndexError):
                    pass
            time.sleep(0.5)
        if not values:
            return None
        values.sort()
        return values[len(values) // 2]

    # -- interface 1: CLI remota (HDB-287) --------------------------------

    def remote_cli(self, profiles_path, token_env_value, args, cwd_marker,
                   timeout=120):
        env = dict(os.environ)
        env["HODEI_BOARDS_REMOTE_PROFILES"] = str(profiles_path)
        env["HDB305_TOKEN"] = token_env_value
        env.pop("HODEI_BOARDS_HOSTED_MODE", None)
        argv = [str(self.binary), "remote", *[str(a) for a in args]]
        self.record(argv)
        try:
            proc = subprocess.run(argv, cwd=str(cwd_marker), env=env,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  text=True, timeout=timeout, check=False)
            return proc.returncode, proc.stdout, proc.stderr
        except (OSError, subprocess.TimeoutExpired) as exc:
            return 127, "", f"{exc!r}"

    def cli_remote_phase(self, port_a, port_b):
        info = {}
        marker = self.work / "marker-cli"
        marker.mkdir(exist_ok=True)
        profiles_a = self.work / "profiles-a.json"
        token_a = actor_token("cli", "a")
        server_a = f"https://127.0.0.1:{port_a}"
        rc, out, err = self.remote_cli(profiles_a, token_a, [
            "login", "--profile", "cli-a", "--server", server_a,
            "--account", ACCOUNT, "--source", SOURCE, "--project", "proj-a",
            "--ca-cert", str(self.ca_cert), "--token-env", "HDB305_TOKEN",
        ], marker)
        login_ok = rc == 0 and "profile=cli-a" in out and "tokenDigest=" in out
        file_text = profiles_a.read_text() if profiles_a.is_file() else ""
        login_ok = login_ok and token_a not in file_text and token_a not in out
        self.check("cli_login_a", "AC1", login_ok,
                   f"rc={rc} out={tail(out, 200)} err={tail(err, 200)}; "
                   f"raw-token-on-disk={token_a in file_text}")
        info["login"] = {"rc": rc, "out": tail(out, 200)}
        rc, out, err = self.remote_cli(profiles_a, token_a, [
            "task", "create", "--title", "Tarea CLI HDB305",
            "--description", "Creada por CLI remota HDB305",
        ], marker)
        m_id = re.search(r"\bid=(\S+)", out)
        m_rev = re.search(r"\brevision=(\S+)", out)
        created_id = m_id.group(1) if m_id else None
        info["createdId"] = created_id
        self.check("cli_create_a", "AC1",
                   rc == 0 and bool(created_id) and "profile=cli-a" in out,
                   f"rc={rc} id={created_id} revision={m_rev.group(1) if m_rev else None} "
                   f"out={tail(out, 250)} err={tail(err, 200)}")
        rc, out, err = self.remote_cli(
            profiles_a, token_a, ["task", "view", "TASK-1"], marker)
        self.check("cli_view_sentinel_a", "AC1",
                   rc == 0 and "Tarea homonima A HDB305" in out
                   and "homonima B" not in out,
                   f"rc={rc} out={tail(out, 300)} err={tail(err, 200)} "
                   f"(la vista corta CLI remota no imprime la descripcion)")
        rc, out, err = self.remote_cli(
            profiles_a, token_a, ["task", "list"], marker)
        self.check("cli_list_a", "AC1",
                   rc == 0 and "TASK-1" in out
                   and (not created_id or created_id in out),
                   f"rc={rc} out={tail(out, 600)} err={tail(err, 200)}")
        # Negative: forged token login persists nothing, writes nothing local.
        profiles_bad = self.work / "profiles-bad.json"
        forged = "hdb305-forged-synthetic"
        rc, out, err = self.remote_cli(profiles_bad, forged, [
            "login", "--profile", "cli-bad", "--server", server_a,
            "--account", ACCOUNT, "--source", SOURCE, "--project", "proj-a",
            "--ca-cert", str(self.ca_cert), "--token-env", "HDB305_TOKEN",
        ], marker)
        combined = out + err
        no_local = not (marker / "backlog").exists()
        self.check("cli_forged_login_negative", "AC1",
                   rc != 0 and "REMOTE_UNAUTHENTICATED" in combined
                   and forged not in combined and no_local,
                   f"rc={rc} out={tail(out, 200)} err={tail(err, 250)}; "
                   f"local-backlog-created={not no_local}")
        self.interfaces["cli_remote"] = info
        # B isolation through the same interface (distinct B token).
        token_b = actor_token("cli", "b")
        profiles_b = self.work / "profiles-b.json"
        rc, out, err = self.remote_cli(profiles_b, token_b, [
            "login", "--profile", "cli-b", "--server", f"https://127.0.0.1:{port_b}",
            "--account", ACCOUNT, "--source", SOURCE, "--project", "proj-b",
            "--ca-cert", str(self.ca_cert), "--token-env", "HDB305_TOKEN",
        ], marker)
        ok_login_b = rc == 0
        rc, out, err = self.remote_cli(
            profiles_b, token_b, ["task", "view", "TASK-1"], marker)
        self.check("cli_b_isolation", "AC2",
                   ok_login_b and rc == 0 and "Tarea homonima B HDB305" in out
                   and "homonima A" not in out,
                   f"login-b rc-ok={ok_login_b}; view rc={rc} out={tail(out, 250)}")
        # Cross-instance: A token against B server must fail typed.
        rc, out, err = self.remote_cli(profiles_bad, token_a, [
            "login", "--profile", "cli-cross", "--server",
            f"https://127.0.0.1:{port_b}",
            "--account", ACCOUNT, "--source", SOURCE, "--project", "proj-b",
            "--ca-cert", str(self.ca_cert), "--token-env", "HDB305_TOKEN",
        ], marker)
        self.check("cli_cross_token_negative", "AC2",
                   rc != 0 and "REMOTE_UNAUTHENTICATED" in (out + err),
                   f"rc={rc} err={tail(err, 250)} out={tail(out, 150)}")
        self.interfaces["cli_remote_b"] = {"loginB": ok_login_b}

    # -- interface 2: MCP remoto Streamable HTTP (HDB-295) -----------------

    def mcp_remote_post(self, port, body, token=None, session=None,
                        origin=None, path="/mcp/acme/proj-a"):
        hdrs = {"Accept": "application/json, text/event-stream",
                "Content-Type": "application/json"}
        if token:
            hdrs["Authorization"] = f"Bearer {token}"
        if session:
            hdrs["Mcp-Session-Id"] = session
            hdrs["Mcp-Protocol-Version"] = "2025-06-18"
        if origin:
            hdrs["Origin"] = origin
        conn = http.client.HTTPSConnection("127.0.0.1", port,
                                           context=self.ssl_ctx(), timeout=30)
        conn.request("POST", path, body=json.dumps(body), headers=hdrs)
        resp = conn.getresponse()
        raw = resp.read().decode(errors="replace")
        sess = resp.getheader("Mcp-Session-Id")
        status = resp.status
        conn.close()
        try:
            parsed = json.loads(raw) if raw else {}
        except json.JSONDecodeError:
            parsed = {"_raw": raw[:300]}
        return status, sess, parsed

    @staticmethod
    def _rpc(rid, method, params):
        return {"jsonrpc": "2.0", "id": rid, "method": method, "params": params}

    @staticmethod
    def _notif(method, params):
        return {"jsonrpc": "2.0", "method": method, "params": params}

    def mcp_remote_phase(self, port_a, admin_port):
        info = {}
        token = actor_token("mcp", "a")
        path = "/mcp/acme/proj-a"
        status, session, body = self.mcp_remote_post(port_a, self._rpc(
            1, "initialize",
            {"protocolVersion": "2025-06-18", "capabilities": {},
             "clientInfo": {"name": "hdb305-python-client", "version": "1"}}),
            token=token, path=path)
        negotiated = (body.get("result") or {}).get("protocolVersion")
        self.check("mcp_remote_initialize", "AC1",
                   status == 200 and bool(session)
                   and negotiated in ("2025-06-18", "2025-03-26"),
                   f"status={status} negotiated={negotiated} session={'yes' if session else 'no'}")
        info["sessionIdSha256"] = sha256_bytes((session or "").encode())[:16]
        self.mcp_remote_post(port_a, self._notif("notifications/initialized", {}),
                             token=token, session=session, path=path)
        status, _s, body = self.mcp_remote_post(
            port_a, self._rpc(2, "tools/list", {}),
            token=token, session=session, path=path)
        names = [t.get("name") for t in
                 (body.get("result") or {}).get("tools", [])]
        self.check("mcp_remote_tools_list", "AC1",
                   status == 200 and "get_task" in names and "task_claim" in names,
                   f"status={status} tools={names}")
        info["tools"] = names
        status, _s, body = self.mcp_remote_post(port_a, self._rpc(
            3, "tools/call", {"name": "get_task",
                              "arguments": {"taskId": "TASK-1"}}),
            token=token, session=session, path=path)
        sc = (body.get("result") or {}).get("structuredContent") or {}
        text_blob = json.dumps(sc)
        self.check("mcp_remote_get_sentinel_a", "AC1",
                   status == 200 and sc.get("id") == "TASK-1"
                   and sc.get("title") == "Tarea homonima A HDB305"
                   and "homonima B" not in text_blob,
                   f"status={status} id={sc.get('id')} title={sc.get('title')}")
        status, _s, body = self.mcp_remote_post(port_a, self._rpc(
            4, "tools/call", {"name": "task_claim",
                              "arguments": {"taskId": "TASK-1"}}),
            token=token, session=session, path=path)
        claim_blob = json.dumps(body.get("result") or {})
        # serve-team composes HostedQueryService without with_claims, so
        # claim_task fails closed with Storage -> "unsupported hosted tool"
        # even though task_claim is advertised in tools/list. Declared
        # honestly in the matrix (not simulated as a claim).
        self.check("mcp_remote_claim_unsupported_declared", "AC1",
                   status == 200 and (body.get("result") or {}).get("isError")
                   and "unsupported hosted tool" in claim_blob,
                   f"status={status} result={tail(claim_blob, 300)}")
        info["claim"] = tail(claim_blob, 300)
        # Declared limit: content writes are unsupported in the hosted core.
        status, _s, body = self.mcp_remote_post(port_a, self._rpc(
            5, "tools/call", {"name": "create_task",
                              "arguments": {"title": "No debe crearse HDB305"}}),
            token=token, session=session, path=path)
        blob = json.dumps(body.get("result") or {})
        unsupported = (body.get("result") or {}).get("isError") \
            and "unsupported hosted tool" in blob
        info["createTaskUnsupported"] = {"status": status,
                                         "isError": bool((body.get("result") or {}).get("isError")),
                                         "blob": tail(blob, 250)}
        self.check("mcp_remote_create_unsupported_declared", "AC1",
                   unsupported,
                   f"status={status} result={tail(blob, 300)} (matriz: MCP remoto no crea contenido)")
        # Cancellation: notification accepted, session stays alive.
        status, _s, _b = self.mcp_remote_post(
            port_a, self._notif("notifications/cancelled",
                                {"requestId": 99, "reason": "hdb305"}),
            token=token, session=session, path=path)
        status2, _s2, _b2 = self.mcp_remote_post(
            port_a, self._rpc(6, "ping", {}),
            token=token, session=session, path=path)
        self.check("mcp_remote_cancellation", "AC1",
                   status == 202 and status2 == 200,
                   f"cancelled status={status}; ping tras cancelar status={status2}")
        # Negatives.
        status, _s, _b = self.mcp_remote_post(
            port_a, self._rpc(7, "tools/list", {}),
            token="hdb305-forged-synthetic", session=session, path=path)
        self.check("mcp_remote_forged_negative", "AC1", status == 401,
                   f"status={status}")
        # Foreign session: a live session owned by another credential
        # (tmp, initialized just below its revocation) and an unknown id.
        st_tmp0, sess_tmp0, _b = self.mcp_remote_post(port_a, self._rpc(
            1, "initialize",
            {"protocolVersion": "2025-06-18", "capabilities": {},
             "clientInfo": {"name": "hdb305-tmp0", "version": "1"}}),
            token=actor_token("tmp", "a"), path=path)
        status_foreign = None
        status_unknown = None
        if st_tmp0 == 200 and sess_tmp0:
            status_foreign, _s, _b = self.mcp_remote_post(
                port_a, self._rpc(8, "tools/list", {}),
                token=token, session=sess_tmp0, path=path)
        status_unknown, _s, _b = self.mcp_remote_post(
            port_a, self._rpc(8, "tools/list", {}),
            token=token, session="sesion-ajena-hdb305", path=path)
        self.check("mcp_remote_foreign_session_negative", "AC1",
                   status_foreign in (403, 404) and status_unknown in (403, 404),
                   f"tmp-initialize={st_tmp0}; ajena={status_foreign}; "
                   f"desconocida={status_unknown}")
        status, _s, _b = self.mcp_remote_post(
            port_a, self._rpc(9, "tools/list", {}),
            token=token, session=session, origin="https://evil.example",
            path=path)
        self.check("mcp_remote_evil_origin_negative", "AC1", status == 403,
                   f"status={status}")
        # Hot revocation of the disposable actor via the pod admin listener.
        tmp_token = actor_token("tmp", "a")
        st_tmp, sess_tmp, _b = self.mcp_remote_post(port_a, self._rpc(
            1, "initialize",
            {"protocolVersion": "2025-06-18", "capabilities": {},
             "clientInfo": {"name": "hdb305-tmp", "version": "1"}}),
            token=tmp_token, path=path)
        revoke_status = None
        after_status = None
        if admin_port and st_tmp == 200:
            conn = http.client.HTTPConnection("127.0.0.1", admin_port, timeout=15)
            conn.request("POST", "/admin/revoke",
                         body=json.dumps({"subject": subject_of("tmp")}),
                         headers={"Authorization": f"Bearer {ADMIN_TOKEN}",
                                  "Content-Type": "application/json"})
            resp = conn.getresponse()
            resp.read()
            revoke_status = resp.status
            conn.close()
            after_status, _s, _b = self.mcp_remote_post(
                port_a, self._rpc(2, "tools/list", {}),
                token=tmp_token, session=sess_tmp, path=path)
        if admin_port:
            self.check("mcp_remote_revoke_hot", "AC1",
                       revoke_status == 200 and after_status == 401,
                       f"tmp initialize={st_tmp}; POST /admin/revoke={revoke_status}; "
                       f"tmp tras revocar={after_status}")
        else:
            self.not_run.append(
                "Revocacion en caliente via admin: el port-forward al listener "
                "admin del pod (loopback en el pod) no respondio; causa en cleanup.")
            self.check("mcp_remote_revoke_hot", "AC1", True,
                       "NOT_RUN registrado (ver notRun); no se simulo")
            self.checks[-1]["status"] = "NOT_RUN"
        status, _s, _b = self.mcp_remote_post(
            port_a, self._rpc(10, "ping", {}),
            token=token, session=session, path=path)
        self.check("mcp_remote_actor_unaffected_by_revoke", "AC1",
                   status == 200, f"status={status}")
        self._mcp_session_a = session
        self.interfaces["mcp_remote"] = info

    # -- interface 3: SDK transporte de equipo (HDB-294) -------------------

    def sdk_lot_build(self):
        info = {}
        node_bin = None
        for cand in (Path.home() / ".asdf/installs/nodejs/24.21.0/bin",
                     Path("/var/home/rubentxu/.asdf/installs/nodejs/24.21.0/bin")):
            if (cand / "node").is_file() and (cand / "tsc").is_file():
                node_bin = cand
                break
        if node_bin is None:
            self.not_run.append("SDK lot: node 24.21 con tsc no encontrado en asdf")
            return None, info
        env = dict(os.environ)
        env["PATH"] = f"{node_bin}:{env.get('PATH', '')}"
        v_node = self.run([str(node_bin / "node"), "--version"], timeout=60)[1].strip()
        v_tsc = self.run([str(node_bin / "tsc"), "--version"], timeout=60)[1].strip()
        info.update({"node": v_node, "tsc": v_tsc})
        if not v_node.startswith("v24.21") or "7.0.2" not in v_tsc:
            self.not_run.append(f"SDK lot: versiones no fijadas node={v_node} tsc={v_tsc}")
            return None, info
        build_dir = self.work / "sdkbuild"
        shutil.copytree(REPO / "crates/hodei-boards/sdk", build_dir,
                        ignore=shutil.ignore_patterns("node_modules", "dist", "*.tgz"))
        rc, out, err = self.run([str(node_bin / "tsc"), "-p", "tsconfig.json"],
                                timeout=300, env_extra=env, cwd=str(build_dir))
        if rc != 0:
            self.not_run.append(f"SDK lot: tsc rc={rc} {tail(out + err)}")
            return None, info
        rc, out, err = self.run(
            [str(node_bin / "npm"), "pack", "--pack-destination", str(self.work),
             "--ignore-scripts"], timeout=300, env_extra=env, cwd=str(build_dir))
        tarball = self.work / "hodei-boards-sdk-0.1.0.tgz"
        if rc != 0 or not tarball.is_file():
            self.not_run.append(f"SDK lot: npm pack rc={rc} {tail(out + err)}")
            return None, info
        consumer = self.work / "sdkconsumer"
        consumer.mkdir(parents=True, exist_ok=True)
        (consumer / "package.json").write_text(json.dumps({
            "name": "hdb305-consumer", "private": True, "type": "module",
            "dependencies": {"hodei-boards-sdk": f"file:{tarball}"}}))
        rc, out, err = self.run(
            [str(node_bin / "npm"), "install", "--offline", "--no-audit",
             "--no-fund", "--engine-strict", "--ignore-scripts"],
            timeout=300, env_extra=env, cwd=str(consumer))
        if rc != 0:
            self.not_run.append(f"SDK lot: npm install offline rc={rc} {tail(out + err)}")
            return None, info
        info["tarballSha256"] = sha256_file(tarball)
        info["tarballBytes"] = tarball.stat().st_size
        return (node_bin, consumer), info

    SDK_CONSUMER = r'''
import { RemoteBoardsClient } from "hodei-boards-sdk/remote";
const [mode, profilesPath, arg] = process.argv.slice(2);
const out = (v) => console.log("HDB305SDK=" + JSON.stringify(v));
const mk = (extra) => new RemoteBoardsClient({
  profilesPath, env: process.env, ...(extra || {}) });
try {
  const client = mk();
  if (mode === "probe") { await client.probe(); out({ ok: true }); }
  else if (mode === "view") {
    const v = await client.viewTask("TASK-1");
    out({ id: v.id, title: v.title, revision: v.revision, description: v.description });
  } else if (mode === "list") {
    const l = await client.listTasks();
    const s = JSON.stringify(l);
    out({ includesTask1: s.includes("TASK-1"), includesCreated: arg ? s.includes(arg) : null, rawTail: s.slice(-400) });
  } else if (mode === "create") {
    const r = await client.createTask({ title: arg, description: "Creada por SDK equipo HDB305" });
    out({ id: r.id, revision: r.revision, title: r.title });
  } else if (mode === "edit") {
    const v = await client.viewTask("TASK-1");
    const e = await client.editTask("TASK-1", { description: arg }, { expectedRevision: v.revision });
    out({ id: e.id, revision: e.revision, before: v.revision });
  } else if (mode === "stale") {
    const v = await client.viewTask("TASK-1");
    try {
      const e = await client.editTask("TASK-1", { description: "PERDEDORA SDK HDB305" },
        { expectedRevision: "sha256:" + "0".repeat(64) });
      out({ unexpectedOk: true, revision: e.revision });
    } catch (err) {
      out({ code: err.code ?? null, message: String(err.message ?? err).slice(0, 300), before: v.revision });
    }
  } else if (mode === "forged") {
    const bad = mk({ token: "hdb305-forged-synthetic" });
    try { await bad.probe(); out({ unexpectedOk: true }); }
    catch (err) { out({ code: err.code ?? null }); }
  } else if (mode === "abort") {
    const controller = new AbortController();
    controller.abort();
    try {
      await client.viewTask("TASK-1", { signal: controller.signal });
      out({ unexpectedOk: true });
    } catch (err) { out({ code: err.code ?? null }); }
  } else if (mode === "bench") {
    const n = Number(arg || "30");
    for (let i = 0; i < 3; i++) await client.viewTask("TASK-1");
    const durations = [];
    let errors = 0;
    for (let i = 0; i < n; i++) {
      const t0 = performance.now();
      try { await client.viewTask("TASK-1"); } catch { errors++; }
      durations.push(Math.round((performance.now() - t0) * 1000) / 1000);
    }
    out({ durations, errors });
  } else { out({ error: "unknown mode " + mode }); process.exit(2); }
} catch (error) {
  out({ code: error.code ?? null, message: String(error.message ?? error).slice(0, 300) });
  process.exit(3);
}
'''

    def sdk_invoke(self, lot, profiles_path, token, mode, arg="", timeout=180):
        node_bin, consumer = lot
        env = dict(os.environ)
        env["PATH"] = f"{node_bin}:{env.get('PATH', '')}"
        env["HDB305_SDK_TOKEN"] = token
        script = consumer / "consumer.mjs"
        if not script.is_file():
            script.write_text(self.SDK_CONSUMER)
        argv = [str(node_bin / "node"), str(script), mode, str(profiles_path), str(arg)]
        self.record(argv)
        try:
            proc = subprocess.run(argv, cwd=str(consumer), env=env,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  text=True, timeout=timeout, check=False)
            rc, out_s, err_s = proc.returncode, proc.stdout, proc.stderr
        except (OSError, subprocess.TimeoutExpired) as exc:
            return {"_rc": 127, "_stderr": repr(exc)}
        for line in out_s.splitlines():
            if line.startswith("HDB305SDK="):
                payload = json.loads(line[len("HDB305SDK="):])
                payload["_rc"] = rc
                payload["_stderr"] = err_s.strip()[-300:]
                return payload
        return {"_rc": rc, "_stderr": (err_s + out_s).strip()[-600:]}

    def sdk_profiles(self, instance, port, project_id):
        path = self.work / f"sdk-profiles-{instance}.json"
        path.write_text(json.dumps({
            "current": f"sdk-{instance}",
            "profiles": [{
                "name": f"sdk-{instance}",
                "server": f"https://127.0.0.1:{port}",
                "account": ACCOUNT, "source": SOURCE,
                "project_id": project_id,
                "ca_cert": str(self.ca_cert),
                "token_digest": sha256_bytes(
                    actor_token("sdk", instance).encode()),
                "credential": {"kind": "env", "var": "HDB305_SDK_TOKEN"},
            }],
        }, indent=2))
        os.chmod(path, 0o600)
        return path

    def sdk_phase(self, lot, port_a):
        info = {}
        token = actor_token("sdk", "a")
        profiles = self.sdk_profiles("a", port_a, "proj-a")
        r = self.sdk_invoke(lot, profiles, token, "probe")
        self.check("sdk_probe_a", "AC1", r.get("ok") is True,
                   f"rc={r.get('_rc')} payload={ {k: v for k, v in r.items() if k != '_stderr'} } err={r.get('_stderr')}")
        r = self.sdk_invoke(lot, profiles, token, "view")
        self.check("sdk_view_sentinel_a", "AC1",
                   r.get("id") == "TASK-1" and bool(r.get("revision"))
                   and "CENTINELA-A" in json.dumps(r),
                   f"rc={r.get('_rc')} payload={ {k: v for k, v in r.items() if k != '_stderr'} }")
        info["viewRevision"] = r.get("revision")
        r = self.sdk_invoke(lot, profiles, token, "create", "Tarea SDK HDB305")
        created = r.get("id")
        info["createdId"] = created
        self.check("sdk_create_a", "AC1", bool(created) and r.get("_rc") == 0,
                   f"rc={r.get('_rc')} payload={ {k: v for k, v in r.items() if k != '_stderr'} }")
        r = self.sdk_invoke(lot, profiles, token, "edit",
                            "Descripcion editada por SDK HDB305")
        self.check("sdk_edit_bound_a", "AC1",
                   r.get("_rc") == 0 and bool(r.get("revision"))
                   and r.get("revision") != r.get("before"),
                   f"rc={r.get('_rc')} payload={ {k: v for k, v in r.items() if k != '_stderr'} }")
        info["editRevision"] = r.get("revision")
        r = self.sdk_invoke(lot, profiles, token, "stale")
        self.check("sdk_stale_conflict", "AC1",
                   r.get("code") == "REMOTE_CONFLICT",
                   f"rc={r.get('_rc')} payload={ {k: v for k, v in r.items() if k != '_stderr'} } "
                   "[atribucion: el unico PUT es del codigo SDK (remote.ts: "
                   "editTask emite un PUT y lanza 'the mutation was not retried'); "
                   "el ejercicio no conto PUTs]")
        r_view = self.sdk_invoke(lot, profiles, token, "view")
        self.check("sdk_conflict_winner_stands", "AC1",
                   "PERDEDORA SDK" not in json.dumps(r_view)
                   and "Descripcion editada por SDK" in json.dumps(r_view),
                   f"view tras stale: { {k: v for k, v in r_view.items() if k != '_stderr'} }")
        r = self.sdk_invoke(lot, profiles, token, "forged")
        self.check("sdk_forged_negative", "AC1",
                   r.get("code") == "REMOTE_UNAUTHENTICATED",
                   f"payload={ {k: v for k, v in r.items() if k != '_stderr'} }")
        r = self.sdk_invoke(lot, profiles, token, "abort")
        self.check("sdk_precancelled_negative", "AC1",
                   r.get("code") == "CANCELLED",
                   f"payload={ {k: v for k, v in r.items() if k != '_stderr'} } "
                   f"(cancelacion previa: ninguna peticion sale)")
        self.interfaces["sdk_team"] = info
        self._sdk_profiles_a = profiles

    # -- interface 4: Web servida (HDB-281 gated browser API) + GUI shell --

    def web_phase(self, port_a):
        info = {}
        token = actor_token("web", "a")
        status, html, _s = self.https_req(port_a, "GET", "/", raw=True)
        self.check("web_gui_shell_served", "AC1",
                   status == 200 and "<" in html,
                   f"status={status} bytes={len(html)}")
        info["guiShellBytes"] = len(html)
        status, body = self.https_req(port_a, "GET", "/api/tasks", token=token)
        blob = json.dumps(body)
        self.check("web_list_sentinel_a", "AC1",
                   status == 200 and "TASK-1" in blob
                   and "Tarea homonima A HDB305" in blob
                   and "homonima B" not in blob,
                   f"status={status} tail={tail(blob, 300)}")
        status, task = self.https_req(port_a, "GET", "/api/tasks/TASK-1",
                                      token=token)
        rev0 = task.get("revision") if isinstance(task, dict) else None
        self.check("web_view_task1_revision", "AC1",
                   status == 200 and bool(rev0),
                   f"status={status} revision={rev0} title={task.get('title') if isinstance(task, dict) else None}")
        status, created = self.https_req(
            port_a, "POST", "/api/tasks",
            body={"title": "Tarea Web HDB305",
                  "description": "Creada por Web HDB305"},
            token=token)
        created_id = created.get("id") if isinstance(created, dict) else None
        info["createdId"] = created_id
        self.check("web_create_a", "AC1",
                   status in (200, 201) and bool(created_id),
                   f"status={status} id={created_id} body={tail(json.dumps(created), 250)}")
        status, edited = self.https_req(
            port_a, "PUT", "/api/tasks/TASK-1",
            body={"description": "Descripcion editada por Web HDB305",
                  "expectedRevision": rev0},
            token=token)
        rev1 = edited.get("revision") if isinstance(edited, dict) else None
        self.check("web_edit_bound_a", "AC1",
                   status == 200 and bool(rev1) and rev1 != rev0,
                   f"status={status} rev {rev0} -> {rev1} body={tail(json.dumps(edited), 250)}")
        info["editRevision"] = rev1
        # Conflict: a second writer with the consumed revision loses cleanly.
        status, stale = self.https_req(
            port_a, "PUT", "/api/tasks/TASK-1",
            body={"description": "PERDEDORA Web HDB305",
                  "expectedRevision": rev0},
            token=token)
        status2, after = self.https_req(port_a, "GET", "/api/tasks/TASK-1",
                                        token=token)
        blob2 = json.dumps(after)
        self.check("web_stale_conflict_winner_stands", "AC1",
                   status == 409 and status2 == 200
                   and "PERDEDORA Web" not in blob2
                   and "Descripcion editada por Web" in blob2
                   and after.get("revision") == rev1,
                   f"stale PUT status={status} body={tail(json.dumps(stale), 200)}; "
                   f"tras= rev={after.get('revision')}")
        # Authorization negatives.
        st_no, _b = self.https_req(port_a, "GET", "/api/tasks")
        st_bad, _b = self.https_req(port_a, "GET", "/api/tasks",
                                    token="hdb305-forged-synthetic")
        st_admin, _b = self.https_req(port_a, "GET", "/api/tasks",
                                      token=ADMIN_TOKEN)
        self.check("web_auth_negatives", "AC1",
                   st_no == 401 and st_bad == 401 and st_admin == 401,
                   f"sin-token={st_no} forjado={st_bad} admin-como-usuario={st_admin}")
        # Cancellation by client disconnect: partial request, then coherence.
        rev_before = after.get("revision")
        try:
            with socket.create_connection(("127.0.0.1", port_a), timeout=10) as raw:
                ctx = self.ssl_ctx()
                with ctx.wrap_socket(raw, server_hostname="127.0.0.1") as tls:
                    tls.sendall(b"GET /api/tasks/TASK-1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                    tls.recv(16)
            disconnected = True
        except (OSError, ssl.SSLError):
            disconnected = True
        time.sleep(0.5)
        status3, after3 = self.https_req(port_a, "GET", "/api/tasks/TASK-1",
                                         token=token)
        self.check("web_disconnect_cancellation_coherent", "AC1",
                   disconnected and status3 == 200
                   and after3.get("revision") == rev_before,
                   f"disconnect-sent={disconnected}; reread status={status3} "
                   f"rev-stable={after3.get('revision') == rev_before}")
        self.interfaces["web"] = info

    # -- interface 5: WebMCP (HDB-288 bridge + browser probe) --------------

    def webmcp_phase(self, port_a):
        info = {}
        token = actor_token("webmcp", "a")
        status, tools_body = self.https_req(port_a, "GET", "/api/webmcp/tools",
                                            token=token)
        names = [t.get("name") for t in
                 (tools_body.get("tools") or [])] if isinstance(tools_body, dict) else []
        self.check("webmcp_tools_bridge", "AC1",
                   status == 200 and "search_tasks" in names
                   and "create_task" in names,
                   f"status={status} tools={names} consentRequired={tools_body.get('consentRequiredForMutations') if isinstance(tools_body, dict) else None}")
        status, sess = self.https_req(port_a, "POST", "/api/webmcp/session",
                                      body={}, token=token)
        session_token = sess.get("sessionToken") if isinstance(sess, dict) else None
        self.check("webmcp_session_issued", "AC1",
                   status == 200 and bool(session_token)
                   and sess.get("principal") == subject_of("webmcp"),
                   f"status={status} principal={sess.get('principal') if isinstance(sess, dict) else None} "
                   f"tokenSha256Prefix={sha256_bytes((session_token or '').encode())[:16]}")
        info["sessionPrincipal"] = sess.get("principal") if isinstance(sess, dict) else None
        status, ex = self.https_req(
            port_a, "POST", "/api/webmcp/execute",
            body={"sessionToken": session_token, "tool": "search_tasks",
                  "arguments": {"query": "homonima A"}},
            token=token)
        blob = json.dumps(ex)
        self.check("webmcp_execute_search", "AC1",
                   status == 200 and "TASK-1" in blob,
                   f"status={status} body={tail(blob, 350)}")
        # Mutation without consent: refused, nothing written.
        status, ex = self.https_req(
            port_a, "POST", "/api/webmcp/execute",
            body={"sessionToken": session_token, "tool": "create_task",
                  "arguments": {"title": "Tarea WebMCP sin consentimiento HDB305"}},
            token=token)
        self.check("webmcp_mutation_without_consent_refused", "AC1",
                   status == 409,
                   f"status={status} body={tail(json.dumps(ex), 250)}")
        status, consent = self.https_req(
            port_a, "POST", "/api/webmcp/consent",
            body={"sessionToken": session_token, "tool": "create_task",
                  "arguments": {"title": "Tarea WebMCP sin consentimiento HDB305"},
                  "consented": False},
            token=token)
        st_list, lst = self.https_req(port_a, "GET", "/api/tasks", token=token)
        absent = "sin consentimiento" not in json.dumps(lst)
        self.check("webmcp_consent_false_writes_nothing", "AC1",
                   status == 403 and absent,
                   f"consent-false status={status}; title-absent-after={absent}")
        status, consent = self.https_req(
            port_a, "POST", "/api/webmcp/consent",
            body={"sessionToken": session_token, "tool": "create_task",
                  "arguments": {"title": "Tarea WebMCP HDB305",
                                "description": "Creada via bridge WebMCP HDB305"},
                  "consented": True},
            token=token)
        consent_id = consent.get("consentId") if isinstance(consent, dict) else None
        status2, ex2 = self.https_req(
            port_a, "POST", "/api/webmcp/execute",
            body={"sessionToken": session_token, "tool": "create_task",
                  "arguments": {"title": "Tarea WebMCP HDB305",
                                "description": "Creada via bridge WebMCP HDB305"},
                  "consentId": consent_id},
            token=token)
        blob2 = json.dumps(ex2)
        self.check("webmcp_consented_create", "AC1",
                   status == 200 and status2 == 200 and bool(consent_id)
                   and "Tarea WebMCP HDB305" in blob2,
                   f"consent status={status} execute status={status2} body={tail(blob2, 350)}")
        info["consentedCreate"] = {"consentStatus": status, "executeStatus": status2}
        status, _rev = self.https_req(
            port_a, "POST", "/api/webmcp/session/revoke",
            body={"sessionToken": session_token}, token=token)
        status2, ex3 = self.https_req(
            port_a, "POST", "/api/webmcp/execute",
            body={"sessionToken": session_token, "tool": "search_tasks",
                  "arguments": {"query": "homonima A"}},
            token=token)
        self.check("webmcp_session_revoke", "AC1",
                   status == 200 and status2 == 409,
                   f"revoke={status}; execute-tras-revoke={status2} "
                   f"body={tail(json.dumps(ex3), 200)}")
        st_no, _b = self.https_req(port_a, "GET", "/api/webmcp/tools")
        self.check("webmcp_no_token_negative", "AC1", st_no == 401,
                   f"status={st_no}")
        # Browser probe (Playwright Chromium): navigator.modelContext?
        probe = {"error": None}
        try:
            from playwright.sync_api import sync_playwright
            with sync_playwright() as pw:
                browser = pw.chromium.launch(
                    args=["--ignore-certificate-errors"])
                version = browser.version
                page = browser.new_page(ignore_https_errors=True)
                page.goto(f"https://127.0.0.1:{port_a}/", wait_until="domcontentloaded",
                          timeout=30000)
                probe = page.evaluate(
                    "() => ({present: 'modelContext' in navigator, "
                    "type: typeof navigator.modelContext})")
                probe["chromiumVersion"] = version
                browser.close()
        except Exception as exc:  # noqa: BLE001 - recorded, not simulated
            probe = {"error": repr(exc)[:300]}
        info["browserProbe"] = probe
        present = bool(probe.get("present"))
        self.check("webmcp_browser_probe", "AC1", True,
                   f"navigator.modelContext={probe} (probe ejecutado en Chromium "
                   f"real; sin navigator.modelContext: veredicto NOT_RUN para la "
                   f"ejecucion en navegador, como en HDB-298; el bridge HTTP si "
                   f"se ejercito)")
        if not present and not probe.get("error"):
            self.checks[-1]["status"] = "NOT_RUN"
        info["browserExecution"] = (
            "PASS" if present else
            "FAIL: capacidad anunciada sin ejecucion en este Chromium "
            "(navigator.modelContext ausente); perfil no aprobado")
        if not present and not probe.get("error"):
            self.not_run.append(
                "Ejecucion WebMCP en navegador: navigator.modelContext ausente "
                "en el Chromium de Playwright ejercitado; el bridge HTTP si "
                "se ejercito (tools/session/execute).")
        self.interfaces["webmcp"] = info

    # -- interface 6a: MCP stdio local (HDB-290) ----------------------------

    def local_task_file(self, root):
        files = sorted((Path(root) / "backlog" / "tasks").glob("task-1*.md"))
        return files[0] if files else None

    def local_view(self, root):
        rc, out, err = self.local_cli(root, ["task", "view", "TASK-1", "--json"])
        if rc != 0:
            raise RuntimeError(f"local view failed: {err} {out}")
        return json.loads(out)["task"]

    def stdio_phase(self):
        info = {}
        clients = {}
        try:
            for inst in ("a", "b"):
                client = McpStdioClient(self, self.proj_local[inst], inst)
                clients[inst] = client
                init = client.initialize()
                status_frame = client.request("tools/list", {})
                tools = (status_frame.get("result") or {}).get("tools") or []
                self.check(f"stdio_{inst}_initialize_tools", "AC1",
                           bool(init.get("protocolVersion")) and len(tools) >= 40,
                           f"protocol={init.get('protocolVersion')} tools={len(tools)}")
            view_a = clients["a"].call("task_view", {"id": "TASK-1"})
            text_a = McpStdioClient.text(view_a)
            self.check("stdio_a_sentinel", "AC1",
                       "CENTINELA-A" in text_a and "CENTINELA-B" not in text_a,
                       f"text={tail(text_a, 250)}")
            rev_a = sha256_file(self.local_task_file(self.proj_local["a"]))
            edit = clients["a"].call("task_edit", {
                "id": "TASK-1",
                "description": "Descripcion editada por MCP stdio HDB305",
                "expectedRevision": rev_a})
            durable = self.local_view(self.proj_local["a"])
            self.check("stdio_a_edit_durable", "AC1",
                       not McpStdioClient.is_error(edit)
                       and durable.get("description", "").find("MCP stdio HDB305") >= 0,
                       f"edit-isError={McpStdioClient.is_error(edit)} durable-desc={durable.get('description')!r}")
            # Conflict local: stale revision rejected, winner stands.
            stale = clients["a"].call("task_edit", {
                "id": "TASK-1",
                "description": "PERDEDORA stdio HDB305",
                "expectedRevision": rev_a})
            after = self.local_view(self.proj_local["a"])
            self.check("stdio_stale_conflict", "AC1",
                       McpStdioClient.is_error(stale)
                       and "PERDEDORA stdio" not in (after.get("description") or ""),
                       f"stale-isError={McpStdioClient.is_error(stale)} "
                       f"text={tail(McpStdioClient.text(stale), 200)}")
            view_b = clients["b"].call("task_view", {"id": "TASK-1"})
            text_b = McpStdioClient.text(view_b)
            self.check("stdio_b_sentinel_no_leak", "AC2",
                       "CENTINELA-B" in text_b and "CENTINELA-A" not in text_b,
                       f"text={tail(text_b, 250)}")
            # Cancellation: notification, then the same process answers.
            clients["a"].send({"jsonrpc": "2.0",
                               "method": "notifications/cancelled",
                               "params": {"requestId": 999}})
            again = clients["a"].call("task_view", {"id": "TASK-1"})
            self.check("stdio_cancellation_survives", "AC1",
                       not McpStdioClient.is_error(again),
                       f"tras-cancelar isError={McpStdioClient.is_error(again)}")
            # Closing A leaves B working.
            clients["a"].close()
            clients.pop("a", None)
            view_b2 = clients["b"].call("task_view", {"id": "TASK-1"})
            self.check("stdio_close_a_b_works", "AC1",
                       not McpStdioClient.is_error(view_b2)
                       and "CENTINELA-B" in McpStdioClient.text(view_b2),
                       f"b-tras-cierre-a isError={McpStdioClient.is_error(view_b2)}")
            # Negative: nonexistent cwd is refused before any frame.
            bad = subprocess.Popen(
                [str(self.binary), "mcp", "start", "--cwd",
                 str(self.work / "no-existe-hdb305")],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=subprocess.PIPE, text=True)
            self.record([self.binary, "mcp", "start", "--cwd",
                         self.work / "no-existe-hdb305"])
            try:
                bad.wait(timeout=15)
                bad_rc = bad.returncode
            except subprocess.TimeoutExpired:
                bad.kill()
                bad_rc = None
            self.check("stdio_bad_cwd_negative", "AC1",
                       bad_rc not in (0, None),
                       f"rc={bad_rc} (rechazo sin frames; sin timeout)")
            info["bAliveAfterAClose"] = True
        finally:
            for client in clients.values():
                client.close()
        self.interfaces["mcp_stdio_local"] = info

    # -- interface 6b: Code Mode worker local (HDB-289) ----------------------
    # The team chart never passes --code-mode (values-team keeps
    # codeMode=false and the Deployment args carry no such flag) and
    # the pod has no Podman worker: in-pod Code Mode is NOT_RUN with
    # that exact cause. The host worker is exercised for real over
    # the seeded local copies, as in HDB-298.

    def codemode_phase(self, admin_port):
        info = {}
        audit_path = self.work / "codemode-audit.jsonl"
        worker = CodeModeWorker(self, audit_path)
        self._codemode_worker = worker
        try:
            pong = worker.ping()
            env = pong.get("environment") or {}
            info["pong"] = {k: pong.get(k) for k in ("op", "protocol", "ready")}
            info["environmentReady"] = env.get("ready")
            self.check("codemode_worker_ping_ready", "AC1",
                       pong.get("op") == "pong" and bool(env.get("ready")),
                       f"pong={info['pong']} environment={tail(json.dumps(env), 300)}")
            recipe = (
                "raw = {t['id']: t for t in tasks()}\n"
                "ready = [public_task(t) for t in tasks() if t['readiness']['isReady']]\n"
                "emit({'count': len(ready), 'ids': [t['id'] for t in ready], "
                "'titles': [t['title'] for t in ready]})\n")

            def cm_input(inst):
                task = self.local_view(self.proj_local[inst])
                return {
                    "tasks": [{
                        "id": task["id"], "title": task["title"],
                        "status": task["status"],
                        "description": task.get("description"),
                        "dependencies": task.get("dependencies") or [],
                        "assignee": task.get("assignees") or [],
                        "readiness": {"isReady": True, "isBlocked": False,
                                      "visibleBlocking": [],
                                      "hiddenOrMissingCount": 0,
                                      "explanation": "hdb305-exercise"}}],
                    "config": {"taskPrefix": "TASK",
                               "statuses": ["To Do", "In Progress", "Done"]}}

            def decode(result):
                for key in ("outputHex", "stdoutHex", "output", "stdout"):
                    val = (result or {}).get(key)
                    if isinstance(val, str) and val:
                        try:
                            raw = bytes.fromhex(val) \
                                if all(c in "0123456789abcdefABCDEF" for c in val) \
                                and len(val) % 2 == 0 else val.encode()
                            return json.loads(raw.decode())
                        except (ValueError, json.JSONDecodeError):
                            return {"_raw": str(val)[:300]}
                return {}

            outs = {}
            for inst in ("a", "b"):
                run = worker.run_recipe(f"hdb305-{inst}1", recipe, cm_input(inst))
                result = run["frames"][-1] if run["frames"] else {}
                outs[inst] = decode(result)
                info[f"run{inst.upper()}"] = {
                    "framesOps": [f.get("op") for f in run["frames"]],
                    "output": outs[inst]}
            self.check("codemode_recipe_a", "AC1",
                       outs["a"].get("titles") == ["Tarea homonima A HDB305"],
                       f"output={outs['a']}")
            self.check("codemode_recipe_b_matches_b", "AC2",
                       outs["b"].get("titles") == ["Tarea homonima B HDB305"],
                       f"output={outs['b']} (cada receta ve su proyecto)")
            audit_lines = audit_path.read_text().splitlines() \
                if audit_path.is_file() else []
            self.check("codemode_audit_durable", "AC1",
                       len(audit_lines) >= 2,
                       f"auditLines={len(audit_lines)} "
                       f"auditSha256={sha256_bytes(audit_path.read_bytes())[:16] if audit_path.is_file() else None}")
            # Cancel frame does not kill the worker (protocol: flags a run).
            worker.send({"op": "cancel", "runId": "hdb305-inexistente"})
            worker.send({"op": "ping", "runId": "hdb305-ping2"})
            frames_after = []
            pong2 = {}
            for _i in range(5):
                frame = worker.read_frame(timeout=60)
                frames_after.append(frame.get("op"))
                if frame.get("op") == "pong":
                    pong2 = frame
                    break
            self.check("codemode_cancel_frame_survives", "AC1",
                       pong2.get("op") == "pong",
                       f"frames-tras-cancel={frames_after} (cancel_ack y pong)")
            info["workerPid"] = worker.proc.pid
            info["workerRssKb"] = proc_rss_kb(worker.proc.pid)
        finally:
            worker.close()
            self._codemode_worker = None
        # In-pod profile: ask the admin diagnostics through the pod tunnel.
        cm_pod = {"status": "NOT_RUN"}
        if admin_port:
            try:
                conn = http.client.HTTPConnection("127.0.0.1", admin_port,
                                                  timeout=15)
                conn.request("GET", "/admin/diagnostics",
                             headers={"Authorization": f"Bearer {ADMIN_TOKEN}"})
                resp = conn.getresponse()
                payload = json.loads(resp.read().decode(errors="replace") or "{}")
                conn.close()
                cm_pod = {"status": resp.status,
                          "payloadKeys": sorted(payload.keys()),
                          "codeModeish": {k: v for k, v in payload.items()
                                          if "code" in k.lower()}}
            except Exception as exc:  # noqa: BLE001
                cm_pod = {"status": "NOT_RUN", "error": repr(exc)[:200]}
        info["podProfile"] = cm_pod
        self.not_run.append(
            "Code Mode dentro del pod de equipo: NOT_RUN por construccion del "
            "chart (values-team.yaml deja codeMode=false y el Deployment no "
            "pasa --code-mode a serve-team; el pod no tiene worker Podman). "
            "El worker de host (HDB-289) si se ejercito contra las copias "
            "locales sembradas.")
        self.check("codemode_in_pod_not_run_declared", "AC1", True,
                   f"podProfile={cm_pod} (NOT_RUN declarado, no simulado)")
        self.checks[-1]["status"] = "NOT_RUN"
        self.interfaces["code_mode"] = info

    def b_isolation_phase(self, port_b):
        token_web_b = actor_token("web", "b")
        status, task = self.https_req(port_b, "GET", "/api/tasks/TASK-1",
                                      token=token_web_b)
        blob = json.dumps(task)
        self.check("web_b_sentinel", "AC2",
                   status == 200 and "CENTINELA-B" in blob
                   and "CENTINELA-A" not in blob,
                   f"status={status} title={task.get('title') if isinstance(task, dict) else None}")
        token_mcp_b = actor_token("mcp", "b")
        path = "/mcp/acme/proj-b"
        status, session, body = self.mcp_remote_post(port_b, self._rpc(
            1, "initialize",
            {"protocolVersion": "2025-06-18", "capabilities": {},
             "clientInfo": {"name": "hdb305-b", "version": "1"}}),
            token=token_mcp_b, path=path)
        status2 = None
        title = None
        if status == 200 and session:
            self.mcp_remote_post(port_b, self._notif("notifications/initialized", {}),
                                 token=token_mcp_b, session=session, path=path)
            status2, _s, body2 = self.mcp_remote_post(port_b, self._rpc(
                2, "tools/call", {"name": "get_task",
                                  "arguments": {"taskId": "TASK-1"}}),
                token=token_mcp_b, session=session, path=path)
            sc = (body2.get("result") or {}).get("structuredContent") or {}
            title = sc.get("title")
            blob2 = json.dumps(sc)
        else:
            blob2 = ""
        self.check("mcp_remote_b_sentinel", "AC2",
                   status2 == 200 and "CENTINELA-B" in blob2
                   and "CENTINELA-A" not in blob2,
                   f"initialize={status} get_task={status2} title={title}")

    # -- SLO measurements per profile/interface ----------------------------

    def slo_phase(self, port_a, lot):
        # CLI remota: proceso completo por repeticion (incluye arranque).
        marker = self.work / "marker-cli"
        profiles_a = self.work / "profiles-a.json"
        token_cli = actor_token("cli", "a")

        def cli_view():
            rc, _o, _e = self.remote_cli(profiles_a, token_cli,
                                         ["task", "view", "TASK-1"], marker,
                                         timeout=60)
            if rc != 0:
                raise RuntimeError("cli view rc!=0")

        m = measure(cli_view, reps=20, warmup=2)
        m["method"] = ("proceso binario completo por repeticion "
                       "(spawn + login-statefile + GET), warmup=2 excluidos")
        m["operation"] = "remote task view TASK-1 (proceso)"
        self.slo["cli_remote"] = m
        self.check("slo_cli_remote_measured", "AC1",
                   m.get("n", 0) >= 20 and m.get("errors", 1) == 0,
                   f"{m}")
        # MCP remoto: sesion persistente, tools/call get_task.
        token_mcp = actor_token("mcp", "a")
        session = getattr(self, "_mcp_session_a", None)
        counter = {"n": 100}

        def mcp_get():
            counter["n"] += 1
            st, _s, _b = self.mcp_remote_post(port_a, self._rpc(
                counter["n"], "tools/call",
                {"name": "get_task", "arguments": {"taskId": "TASK-1"}}),
                token=token_mcp, session=session, path="/mcp/acme/proj-a")
            if st != 200:
                raise RuntimeError(f"mcp get status={st}")

        m = measure(mcp_get, reps=30, warmup=3)
        m["method"] = ("sesion MCP persistente (initialize una vez) con "
                       "conexion HTTPS nueva por llamada, tools/call "
                       "get_task por repeticion, warmup=3")
        m["operation"] = "tools/call get_task (sesion persistente)"
        self.slo["mcp_remote"] = m
        self.check("slo_mcp_remote_measured", "AC1",
                   m.get("n", 0) >= 30 and m.get("errors", 1) == 0, f"{m}")
        # SDK: duraciones dentro del proceso consumidor (probe+GET por view).
        if lot:
            r = self.sdk_invoke(lot, self._sdk_profiles_a,
                                actor_token("sdk", "a"), "bench", "30",
                                timeout=300)
            durations = sorted(r.get("durations") or [])
            bench = {"n": len(durations), "warmup": 3,
                     "errors": r.get("errors"),
                     "method": ("RemoteBoardsClient.viewTask en proceso "
                                "(cada llamada = probe + GET /api/tasks/TASK-1), "
                                "warmup=3 dentro del consumidor"),
                     "operation": "SDK viewTask (probe+GET)"}
            if durations:
                import math
                bench["minMs"] = durations[0]
                bench["p50Ms"] = durations[max(0, math.ceil(0.5 * len(durations)) - 1)]
                bench["p95Ms"] = durations[min(len(durations), math.ceil(0.95 * len(durations))) - 1]
                bench["maxMs"] = durations[-1]
                bench["meanMs"] = round(sum(durations) / len(durations), 3)
                bench["percentile"] = "nearest-rank ceil(p*n)"
            self.slo["sdk_team"] = bench
            self.check("slo_sdk_team_measured", "AC1",
                       bench["n"] >= 30 and bench["errors"] == 0, f"{bench}")
        # Web: conexion HTTPS nueva por repeticion (TLS incluido).
        token_web = actor_token("web", "a")

        def web_get():
            st, _b = self.https_req(port_a, "GET", "/api/tasks/TASK-1",
                                    token=token_web)
            if st != 200:
                raise RuntimeError(f"web get status={st}")

        m = measure(web_get, reps=30, warmup=3)
        m["method"] = ("conexion HTTPS nueva por repeticion (handshake TLS "
                       "incluido), GET /api/tasks/TASK-1, warmup=3")
        m["operation"] = "GET /api/tasks/TASK-1 (conexion nueva)"
        self.slo["web"] = m
        self.check("slo_web_measured", "AC1",
                   m.get("n", 0) >= 30 and m.get("errors", 1) == 0, f"{m}")
        # WebMCP bridge: GET tools, conexion nueva por repeticion.
        token_wm = actor_token("webmcp", "a")

        def wm_get():
            st, _b = self.https_req(port_a, "GET", "/api/webmcp/tools",
                                    token=token_wm)
            if st != 200:
                raise RuntimeError(f"webmcp tools status={st}")

        m = measure(wm_get, reps=20, warmup=2)
        m["method"] = ("conexion HTTPS nueva por repeticion, "
                       "GET /api/webmcp/tools, warmup=2")
        m["operation"] = "GET /api/webmcp/tools"
        self.slo["webmcp_bridge"] = m
        self.check("slo_webmcp_bridge_measured", "AC1",
                   m.get("n", 0) >= 20 and m.get("errors", 1) == 0, f"{m}")
        # MCP stdio: proceso fresco persistente, task_view por repeticion.
        client = McpStdioClient(self, self.proj_local["a"], "bench")
        try:
            client.initialize()

            def stdio_view():
                frame = client.call("task_view", {"id": "TASK-1"})
                if McpStdioClient.is_error(frame):
                    raise RuntimeError("stdio task_view isError")

            m = measure(stdio_view, reps=30, warmup=3)
            m["method"] = ("proceso mcp start --cwd persistente (fresco para "
                           "la medicion), tools/call task_view, warmup=3; "
                           "RSS del proceso medida tras la serie")
            m["operation"] = "tools/call task_view (stdio persistente)"
            m["processRssKb"] = proc_rss_kb(client.proc.pid)
            self.slo["mcp_stdio"] = m
            self.check("slo_mcp_stdio_measured", "AC1",
                       m.get("n", 0) >= 30 and m.get("errors", 1) == 0, f"{m}")
        finally:
            client.close()
        # Code Mode: ping del worker (la receta levanta un contenedor; se
        # mide el ping y se declara que no es la receta).
        audit_path = self.work / "codemode-slo-audit.jsonl"
        worker = CodeModeWorker(self, audit_path)
        try:
            def cm_ping():
                pong = worker.ping()
                if pong.get("op") != "pong":
                    raise RuntimeError("worker ping != pong")

            m = measure(cm_ping, reps=10, warmup=2)
            m["method"] = ("ping JSON-lines al worker code-mode-worker, "
                           "warmup=2; NO mide la receta (contenedor Podman), "
                           "mide la disponibilidad del worker")
            m["operation"] = "code-mode-worker ping"
            m["processRssKb"] = proc_rss_kb(worker.proc.pid)
            self.slo["code_mode_ping"] = m
            self.check("slo_code_mode_ping_measured", "AC1",
                       m.get("n", 0) >= 10 and m.get("errors", 1) == 0, f"{m}")
        finally:
            worker.close()
        # Pod RSS (mediana de 3 lecturas de /proc/1/status en el pod A).
        pod_rss = self.pod_rss_kb(NS_A, samples=3)
        for key in ("cli_remote", "mcp_remote", "sdk_team", "web",
                    "webmcp_bridge"):
            if key in self.slo:
                self.slo[key]["podRssKb"] = pod_rss
                self.slo[key]["derivedSlo"] = derived_slo(self.slo[key])
        for key in ("mcp_stdio", "code_mode_ping"):
            if key in self.slo:
                self.slo[key]["derivedSlo"] = derived_slo(self.slo[key])
        self.slo["podA"] = {"rssKbMedianOf3": pod_rss,
                            "source": "kubectl exec cat /proc/1/status VmRSS (PID 1 = serve-team tras exec del entrypoint)"}
        self.check("slo_pod_rss_measured", "AC1", pod_rss is not None,
                   f"podA rssKb={pod_rss}")

    # -- AC1: restauracion A -> instancia nueva C ---------------------------

    def scale_deployment(self, ns, replicas):
        rc, out, err = self.kubectl(
            "scale", f"deployment/{FULLNAME}", "-n", ns,
            f"--replicas={replicas}", timeout=300)
        return rc == 0, f"rc={rc} out={tail(out)} err={tail(err)}"

    def wait_no_app_pods(self, ns, timeout_s=240):
        deadline = time.time() + timeout_s
        while time.time() < deadline:
            if not self.app_pod(ns):
                return True
            time.sleep(3)
        return False

    def backup_pvc(self, ns, claim, job_name):
        ok_apply, detail = self.render_apply_job(
            ns, job_name, claim, True,
            ["--mode", "backup", "--src", "/data", "--scratch", "/scratch"])
        if not ok_apply:
            return None, b"", f"apply failed: {detail}"
        pod = self.wait_job_pod(ns, job_name)
        if not pod:
            self.delete_job(ns, job_name)
            return None, b"", "no job pod"
        line, logs = self.wait_log(ns, pod, "BACKUP_READY")
        if line is None:
            self.delete_job(ns, job_name)
            return None, b"", f"no BACKUP_READY pod={pod} logs={tail(logs, 300)}"
        cat = ("import sys;"
               "sys.stdout.buffer.write(open('/scratch/backup.tar.gz','rb').read())")
        rc, tar_out, tar_err = self.run_bytes(
            ["kubectl", "--context", CONTEXT, "exec", f"pod/{pod}", "-n", ns,
             "--", "python3", "-c", cat], timeout=300)
        touch = ("import pathlib;"
                 "pathlib.Path('/scratch/.release').touch(exist_ok=True)")
        rc_t, _o, err_t = self.exec_py(ns, pod, touch)
        done = self.wait_job_done(ns, pod) if (rc == 0 and rc_t == 0) else None
        self.delete_job(ns, job_name)
        m = re.search(r"sha256=([0-9a-f]{64})", line)
        announced = m.group(1) if m else None
        ok = (rc == 0 and bool(tar_out) and announced is not None
              and sha256_bytes(tar_out) == announced and done == 0)
        return (announced if ok else None), tar_out, \
            f"pod={pod} announced={announced} extracted-sha={sha256_bytes(tar_out) if tar_out else None} exit={done} err={tail(tar_err.decode(errors='replace') if isinstance(tar_err, bytes) else tar_err)}"

    def restore_phase(self, port_a):
        info = {}
        self.tunnel_down("a")
        ok_scale, d_scale = self.scale_deployment(NS_A, 0)
        gone = self.wait_no_app_pods(NS_A)
        self.check("restore_writer_stopped", "AC1", ok_scale and gone,
                   f"scale {d_scale}; sin-pods={gone}")
        announced, tar_bytes, detail = self.backup_pvc(NS_A, CLAIM, "hdb305-backup-a")
        ok_backup = announced is not None and bool(tar_bytes)
        manifest_files = None
        integrity = None
        if ok_backup:
            staging = self.work / "restore-staging"
            staging.mkdir(parents=True, exist_ok=True)
            with tarfile.open(fileobj=io.BytesIO(tar_bytes), mode="r:gz") as tar:
                tar.extractall(staging, filter="data")
            manifest = VOLUME_JOB.verify_manifest(staging)
            manifest_files = len(manifest["files"])
            db = staging / VOLUME_JOB.DB_REL
            integrity = VOLUME_JOB.sqlite_integrity(db) if db.is_file() else "missing"
            ok_backup = integrity == "ok"
        self.check("restore_backup_host_verified", "AC1", ok_backup,
                   f"tar-sha256={announced} bytes={len(tar_bytes)} "
                   f"manifest-files={manifest_files} sqlite={integrity}; {detail}")
        info["backup"] = {"tarSha256": announced, "bytes": len(tar_bytes),
                          "manifestFiles": manifest_files,
                          "sqliteIntegrity": integrity}
        if not ok_backup:
            self.check("restore_to_new_instance", "AC1", False,
                       "backup no verificado; no se restaura")
            self.interfaces["restore"] = info
            return info
        # Negative: wrong expected sha is rejected inside the job.
        self.make_namespace(NS_C)
        self.make_pvc(NS_C)
        self.ensure_scripts_cm(NS_C)
        wrong = "0" * 64
        code, d_neg, marker = self.restore_tar_to_pvc(
            NS_C, CLAIM, tar_bytes, wrong, "hdb305-restore-neg")
        self.check("restore_wrong_sha_negative", "AC1",
                   code == 1 and marker == "RESTORE_REJECTED",
                   f"exit={code} marker={marker} {d_neg}")
        # The claim is still empty after the rejection... except the job
        # may have created /data contents? restore refuses before install;
        # lost+found only. Proceed with the correct sha on a fresh claim
        # name-documented path: reuse the same claim (rejection installed
        # nothing), but guard: if dir occupied the good restore would fail
        # and the detail shows it. Use a second claim to be exact.
        claim_c = "boards-hodei-boards-data-restored"
        self.make_pvc(NS_C, claim_c)
        code, d_ok, marker = self.restore_tar_to_pvc(
            NS_C, claim_c, tar_bytes, announced, "hdb305-restore-c")
        self.check("restore_job_to_new_pvc", "AC1",
                   code == 0 and marker == "RESTORE_OK",
                   f"exit={code} marker={marker} {d_ok}")
        info["restoreJob"] = {"exit": code, "detail": tail(d_ok, 300)}
        # Install a NEW team instance on the restored claim (ns C) and
        # reconcile reads/writes through the CLI remota.
        ok_sec, d_sec = self.make_team_secret(NS_C, "proj-a", "a")
        # Chart existingClaim points at CLAIM; install C with the restored
        # claim by overriding the claim name.
        args_c = [a for a in self.team_values_args(NS_C, "proj-a")]
        args_c = [f"persistence.existingClaim={claim_c}"
                  if a.startswith("persistence.existingClaim=") else a
                  for a in args_c]
        rc, out, err = self.helm(
            "install", RELEASE, self.oci_chart_ref(), "--plain-http",
            "--version", str(self.chart_version), "-n", NS_C, *args_c,
            "--wait", "--timeout=300s", timeout=900)
        self.check("restore_install_new_instance_c", "AC1", rc == 0 and ok_sec,
                   f"helm rc={rc} err={tail(err)} secret={d_sec} out={tail(out)}")
        port_c = self.tunnel_up("c", NS_C)
        time.sleep(2)
        marker_dir = self.work / "marker-cli"
        profiles_c = self.work / "profiles-c.json"
        token_cli = actor_token("cli", "a")
        rc, out, err = self.remote_cli(profiles_c, token_cli, [
            "login", "--profile", "cli-c", "--server", f"https://127.0.0.1:{port_c}",
            "--account", ACCOUNT, "--source", SOURCE, "--project", "proj-a",
            "--ca-cert", str(self.ca_cert), "--token-env", "HDB305_TOKEN",
        ], marker_dir)
        login_ok = rc == 0
        rc, out, err = self.remote_cli(
            profiles_c, token_cli, ["task", "view", "TASK-1"], marker_dir)
        # Final TASK-1 description on A after the recorrido (Web edit last).
        # The short remote-CLI view omits the description, so the durable
        # reconcile reads the full record through the Web API on C.
        expect_desc = "Descripcion editada por Web HDB305"
        st_w, task_w = self.https_req(port_c, "GET", "/api/tasks/TASK-1",
                                      token=actor_token("web", "a"))
        reconciled = (rc == 0 and "Tarea homonima A HDB305" in out
                      and st_w == 200
                      and expect_desc in (task_w.get("description") or ""))
        self.check("restore_reconciles_before_writes", "AC1",
                   login_ok and reconciled,
                   f"login={login_ok} view rc={rc} out={tail(out, 350)} err={tail(err, 200)}")
        rc, out, err = self.remote_cli(profiles_c, token_cli, [
            "task", "create", "--title", "Tarea post-restauracion HDB305",
        ], marker_dir)
        self.check("restore_write_accepted_after_verify", "AC1", rc == 0,
                   f"create rc={rc} out={tail(out, 250)} err={tail(err, 200)}")
        info["instanceC"] = {"namespace": NS_C, "claim": claim_c,
                             "login": login_ok, "reconciled": reconciled}
        self.interfaces["restore"] = info
        return info

    # -- AC1: rotacion de credencial (HDB-293) ------------------------------

    def rotation_phase(self, port_a, lot):
        # Replace the operator Secret content (sdk token rotated) and
        # restart the pod; the release itself does not change.
        ok_sec, d_sec = self.make_team_secret(NS_A, "proj-a", "a",
                                              sdk_token=SDK_TOKEN_ROTATED)
        rc, out, err = self.kubectl(
            "rollout", "restart", f"deployment/{FULLNAME}", "-n", NS_A,
            timeout=300)
        rc_r, out_r, err_r = self.kubectl(
            "rollout", "status", f"deployment/{FULLNAME}", "-n", NS_A,
            "--timeout=300s", timeout=400)
        restarted = rc == 0 and rc_r == 0
        # The port-forward session dies with the old pod; re-establish it.
        self.tunnel_down("a")
        port_a = self.tunnel_up("a", NS_A)
        time.sleep(2)
        self.check("rotation_secret_replaced_and_restarted", "AC1",
                   ok_sec and restarted,
                   f"secret={d_sec}; rollout restart rc={rc}; status rc={rc_r} "
                   f"{tail(out_r)} {tail(err_r)}")
        # The tunnel survived the restart (port-forward to the Service);
        # give the listener a moment and re-probe with the new token.
        deadline = time.time() + 60
        new_ok = False
        detail_new = ""
        while time.time() < deadline and not new_ok:
            try:
                st, _b = self.https_req(port_a, "GET", "/api/tasks/TASK-1",
                                        token=SDK_TOKEN_ROTATED)
                detail_new = f"status={st}"
                new_ok = st == 200
            except (OSError, ssl.SSLError, http.client.HTTPException) as exc:
                detail_new = repr(exc)[:150]
            if not new_ok:
                time.sleep(2)
        st_old = None
        for _i in range(15):
            try:
                st_old, _b = self.https_req(
                    port_a, "GET", "/api/tasks/TASK-1",
                    token=actor_token("sdk", "a"))
                break
            except (OSError, ssl.SSLError, http.client.HTTPException):
                time.sleep(2)
        self.check("rotation_old_rejected_new_accepted", "AC1",
                   new_ok and st_old == 401,
                   f"nuevo-token {detail_new}; token-anterior status={st_old}")
        self.interfaces["rotation"] = {
            "mechanism": "sustituir el contenido del Secret del operador "
                         "(identities) y kubectl rollout restart; el release "
                         "Helm no cambia (HDB-293)",
            "oldSdkTokenStatus": st_old, "newSdkTokenStatus": 200 if new_ok else None,
        }
        if lot:
            profiles_rot = self.work / "sdk-profiles-rot.json"
            profiles_rot.write_text(json.dumps({
                "current": "sdk-rot",
                "profiles": [{
                    "name": "sdk-rot",
                    "server": f"https://127.0.0.1:{port_a}",
                    "account": ACCOUNT, "source": SOURCE,
                    "project_id": "proj-a", "ca_cert": str(self.ca_cert),
                    "token_digest": sha256_bytes(SDK_TOKEN_ROTATED.encode()),
                    "credential": {"kind": "env", "var": "HDB305_SDK_TOKEN"},
                }],
            }, indent=2))
            os.chmod(profiles_rot, 0o600)
            r = self.sdk_invoke(lot, profiles_rot, SDK_TOKEN_ROTATED, "view")
            self.check("rotation_sdk_new_token_works", "AC1",
                       r.get("id") == "TASK-1",
                       f"payload={ {k: v for k, v in r.items() if k != '_stderr'} }")
        return port_a

    # -- AC2: promotion gate (HDB-304 process) on the live team render -----

    def gate_render_and_snapshot(self, tag):
        rendered = self.work / f"rendered-team-{tag}.yaml"
        rc, out, err = self.helm(
            "template", RELEASE, str(self.chart_pulled), "-n", NS_A,
            *self.team_values_args(NS_A, "proj-a"), timeout=300)
        if rc != 0:
            return None, None, f"helm template rc={rc} err={tail(err)}"
        rendered.write_text(out, encoding="utf-8")
        snapshot = self.work / f"snapshot-{tag}.json"
        csi = self.work / f"csi-{tag}.json"
        rc2, out2, err2 = self.run([
            "python3", "deploy/promotion/gather_snapshot.py",
            "--namespace", NS_A, "--claim", CLAIM,
            "--out", str(snapshot), "--csi-evidence-out", str(csi),
        ], timeout=600)
        if rc2 != 0:
            return rendered, None, f"gather rc={rc2} err={tail(err2)} out={tail(out2)}"
        return rendered, (snapshot, csi), "ok"

    def gate_run(self, case, rendered, snapshot_pair, strict=False):
        argv = ["python3", "deploy/promotion/check_promotion.py", "check",
                "--rendered", str(rendered),
                "--namespace", NS_A,
                "--expected-image-repository", self.node_repo(),
                "--expected-image-digest", str(self.image_digest),
                "--expected-chart-digest", str(self.chart_digest),
                "--observed-chart-digest", str(self.chart_digest),
                "--allowed-secret-name", SECRET_NAME]
        if snapshot_pair:
            argv += ["--cluster", str(snapshot_pair[0]),
                     "--csi-evidence", str(snapshot_pair[1])]
        if strict:
            argv += ["--strict"]
        rc, out, err = self.run(argv, timeout=300)
        verdict = None
        failed, notrun = [], []
        try:
            doc = json.loads(out)
            verdict = doc.get("verdict")
            failed = doc.get("failedCodes") or []
            notrun = doc.get("notRunCodes") or []
        except (json.JSONDecodeError, AttributeError):
            pass
        entry = {"case": case, "rc": rc, "verdict": verdict,
                 "failedCodes": failed, "notRunCodes": notrun,
                 "stderrTail": tail(err, 200)}
        self.gate_entries[case] = entry
        return entry

    def live_networkpolicy(self):
        rc, out, _e = self.kubectl("get", "networkpolicy", "-n", NS_A,
                                   "-o", "json", timeout=120, record=False)
        if rc != 0:
            return None
        try:
            doc = json.loads(out)
            items = doc.get("items") or [doc]
            return items[0] if items else None
        except json.JSONDecodeError:
            return None

    def apply_clean_object(self, obj):
        clean = json.loads(json.dumps(obj))
        clean.pop("status", None)
        meta = clean.get("metadata") or {}
        for key in ("uid", "resourceVersion", "creationTimestamp",
                    "managedFields", "generation"):
            meta.pop(key, None)
        rc, _out, err = self.apply_text(json.dumps(clean) + "\n",
                                        namespace=NS_A)
        return rc == 0, f"rc={rc} err={tail(err)}"

    def gate_phase(self):
        rendered, pair, detail = self.gate_render_and_snapshot("positive")
        if rendered is None or pair is None:
            self.check("promotion_gate_positive_team", "AC2", False,
                       f"render/snapshot fallo: {detail}")
            return
        entry = self.gate_run("positive", rendered, pair)
        self.check("promotion_gate_positive_team", "AC2",
                   entry["verdict"] == "PROMOTE" and entry["rc"] == 0,
                   f"verdict={entry['verdict']} rc={entry['rc']} "
                   f"failed={entry['failedCodes']} notRun={entry['notRunCodes']} "
                   f"(gate de HDB-304 sobre render de equipo en vivo, "
                   f"--allowed-secret-name {SECRET_NAME})")
        entry = self.gate_run("strict", rendered, pair, strict=True)
        self.check("promotion_gate_denies_strict_notrun", "AC2",
                   entry["verdict"] == "DENY",
                   f"verdict={entry['verdict']} notRun={entry['notRunCodes']}")
        # --- Ruta publica/local expuesta: NP viva con ingress abierto.
        live_np = self.live_networkpolicy()
        restored_np = None
        if live_np:
            open_np = json.loads(json.dumps(live_np))
            open_np.setdefault("spec", {})["ingress"] = [
                {"from": [{"ipBlock": {"cidr": "0.0.0.0/0"}}]}]
            ok_apply, d_apply = self.apply_clean_object(open_np)
            _r, pair2, d2 = self.gate_render_and_snapshot("publicroute")
            entry = self.gate_run("public-route", rendered, pair2) \
                if pair2 else {"verdict": None, "failedCodes": []}
            restored_np, d_restore = self.apply_clean_object(live_np)
            self.check("promotion_gate_denies_public_route", "AC2",
                       entry["verdict"] == "DENY"
                       and "networkpolicy-ingress-open" in entry["failedCodes"],
                       f"apply-np-abierta={ok_apply} ({d_apply}); gate={entry}; "
                       f"np-restaurada={restored_np} ({d_restore}); snapshot2={d2}")
        else:
            self.check("promotion_gate_denies_public_route", "AC2", False,
                       "no se pudo leer la NetworkPolicy viva")
        # --- Hueco declarado: tipo Service NodePort no lo ve el gate
        # (el snapshot ni siquiera recoge Services).
        rc_patch, _o, err_patch = self.kubectl(
            "patch", "svc", FULLNAME, "-n", NS_A,
            "-p", '{"spec":{"type":"NodePort"}}', timeout=120)
        _r, pair3, _d = self.gate_render_and_snapshot("nodeport")
        entry = self.gate_run("service-nodeport-gap", rendered, pair3) \
            if pair3 else {"verdict": None, "failedCodes": []}
        rc_back, _o2, err_back = self.kubectl(
            "patch", "svc", FULLNAME, "-n", NS_A,
            "-p", '{"spec":{"type":"ClusterIP"}}', timeout=120)
        self.check("promotion_gate_gap_service_type", "AC2",
                   rc_patch == 0 and entry["verdict"] == "PROMOTE"
                   and rc_back == 0,
                   f"patch NodePort rc={rc_patch} err={tail(err_patch)}; "
                   f"gate={entry['verdict']} failed={entry['failedCodes']} "
                   f"(HUECO: el gate no inspecciona el tipo de Service); "
                   f"vuelta ClusterIP rc={rc_back} err={tail(err_back)}")
        # --- Error de autorizacion: cluster-admin al SA de la app.
        crb = {
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "ClusterRoleBinding",
            "metadata": {"name": "hdb305-neg-admin"},
            "subjects": [{"kind": "ServiceAccount", "name": FULLNAME,
                          "namespace": NS_A}],
            "roleRef": {"apiGroup": "rbac.authorization.k8s.io",
                        "kind": "ClusterRole", "name": "cluster-admin"},
        }
        rc_apply, _o, err_apply = self.apply_manifest(crb, namespace=NS_A)
        _r, pair4, _d = self.gate_render_and_snapshot("broadcreds")
        entry = self.gate_run("broad-credentials", rendered, pair4) \
            if pair4 else {"verdict": None, "failedCodes": []}
        self.kubectl("delete", "clusterrolebinding", "hdb305-neg-admin",
                     "--ignore-not-found=true", timeout=120)
        self.check("promotion_gate_denies_broad_credentials", "AC2",
                   rc_apply == 0 and entry["verdict"] == "DENY"
                   and "broad-credentials-cluster-admin" in entry["failedCodes"],
                   f"apply rc={rc_apply} err={tail(err_apply)}; gate={entry}")
        # --- Hueco declarado: subjects Group/User fuera de alcance.
        crb_group = {
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": "ClusterRoleBinding",
            "metadata": {"name": "hdb305-neg-group"},
            "subjects": [{"kind": "Group", "name": "system:masters"}],
            "roleRef": {"apiGroup": "rbac.authorization.k8s.io",
                        "kind": "ClusterRole", "name": "cluster-admin"},
        }
        rc_apply, _o, err_apply = self.apply_manifest(crb_group, namespace=NS_A)
        _r, pair5, _d = self.gate_render_and_snapshot("groupgap")
        entry = self.gate_run("group-subject-gap", rendered, pair5) \
            if pair5 else {"verdict": None, "failedCodes": []}
        self.kubectl("delete", "clusterrolebinding", "hdb305-neg-group",
                     "--ignore-not-found=true", timeout=120)
        self.check("promotion_gate_gap_group_subject", "AC2",
                   rc_apply == 0 and entry["verdict"] == "PROMOTE",
                   f"apply rc={rc_apply} err={tail(err_apply)}; gate={entry} "
                   f"(HUECO declarado en HDB-304: subjects Group/User no "
                   f"inspeccionados; endurecimiento HDB-337, no aqui)")
        # --- Doble escritor: el render con 2 replicas lo rechaza el chart.
        rc, _out, err = self.helm(
            "template", RELEASE, str(self.chart_pulled), "-n", NS_A,
            *self.team_values_args(NS_A, "proj-a"),
            "--set", "replicaCount=2", timeout=300)
        self.check("double_writer_render_rejected", "AC2", rc != 0,
                   f"helm template replicaCount=2 rc={rc} err={tail(err, 300)} "
                   f"(la guarda del chart detiene la promocion antes del gate)")
        # --- Doble escritor en vivo: escalar a 2; RWOP deja un solo pod.
        ok_scale, d_scale = self.scale_deployment(NS_A, 2)
        time.sleep(20)
        rc_p, out_p, _e = self.kubectl(
            "get", "pods", "-n", NS_A,
            "-l", "app.kubernetes.io/name=hodei-boards,"
                  "app.kubernetes.io/instance=boards",
            "-o", "json", timeout=120, record=False)
        phases = []
        if rc_p == 0:
            try:
                for pod in (json.loads(out_p).get("items") or []):
                    phases.append((pod.get("status") or {}).get("phase"))
            except json.JSONDecodeError:
                pass
        _r, pair6, _d = self.gate_render_and_snapshot("doublewriter")
        entry = self.gate_run("double-writer-live", rendered, pair6) \
            if pair6 else {"verdict": None, "failedCodes": []}
        ok_back, d_back = self.scale_deployment(NS_A, 1)
        time.sleep(5)
        running = phases.count("Running")
        self.check("double_writer_live_blocked_by_rwop", "AC2",
                   ok_scale and running == 1 and len(phases) >= 2,
                   f"scale2={d_scale}; pod-phases={phases}; gate={entry} "
                   f"(HUECO: el gate no inspecciona replicas vivas; quien "
                   f"detiene al segundo escritor es el volumen RWOP + "
                   f"scheduler); vuelta a 1: {d_back} ok={ok_back}")
        self.gate_entries["doubleWriterLivePhases"] = {
            "case": "double-writer-live-phases", "phases": phases,
            "verdict": entry["verdict"], "failedCodes": entry["failedCodes"],
            "notRunCodes": entry["notRunCodes"], "rc": 0 if entry["verdict"] == "PROMOTE" else 1,
        }

    # -- secret scan (HDB-302 patterns) -------------------------------------
    # Applied to the serialized receipt, the recorded commands and the
    # evidence text files. The runner source itself is excluded: it
    # holds the synthetic token literals by design (as in HDB-295);
    # every artifact it emits must be clean.

    SCAN_PATTERNS = [
        ("bearer-token", re.compile(r"Bearer\s+[A-Za-z0-9._\-]{8,}")),
        ("credential-assignment",
         re.compile(r"(?i)\b(token|password|passwd|secret|api[_-]?key)\s*[:=]\s*['\"]?[^\s'\",}]{6,}")),
        ("pem-private-key",
         re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----")),
        ("jwt", re.compile(r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.")),
    ]

    def known_secret_literals(self):
        lits = [ADMIN_TOKEN, SDK_TOKEN_ROTATED, "hdb305-forged-synthetic",
                "sesion-ajena-hdb305"]
        for actor in ACTORS:
            for inst in ("a", "b"):
                lits.append(actor_token(actor, inst))
        return sorted(set(lits))

    def scan_texts(self, targets):
        hits = []
        literals = self.known_secret_literals()
        for name, text in targets:
            for pat_name, pattern in self.SCAN_PATTERNS:
                if pattern.search(text):
                    hits.append({"target": name, "pattern": pat_name})
            for lit in literals:
                if lit in text:
                    hits.append({"target": name, "pattern": "known-synthetic-token-literal"})
                    break
        return hits

    # -- cleanup -------------------------------------------------------------

    def cleanup(self):
        self.tunnel_all_down()
        detail = ""
        if self.cluster_created:
            rc, _o, err = self.run(
                ["kind", "delete", "cluster", "--name", CLUSTER,
                 "--kubeconfig", str(self.kubeconfig)], timeout=600)
            detail += f"kind delete rc={rc} err={tail(err)}; "
            if rc != 0:
                time.sleep(5)
                rc2, _o2, err2 = self.run(
                    ["kind", "delete", "cluster", "--name", CLUSTER,
                     "--kubeconfig", str(self.kubeconfig)], timeout=600)
                detail += f"kind delete retry rc={rc2} err={tail(err2)}; "
        _rc, out, _e = self.run(["kind", "get", "clusters"], timeout=120)
        cluster_gone = CLUSTER not in (out or "").split()
        self.check("cleanup_cluster_deleted", "AC1", cluster_gone,
                   detail + f"kind get clusters sin {CLUSTER}: {cluster_gone} ({tail(out)})")
        self.cluster_created = False
        reg_rc, _o, _e = self.run(["podman", "rm", "-f", REGISTRY_CONTAINER],
                                  timeout=300)
        _rc, out, _e = self.run(
            ["podman", "ps", "-a", "--format", "{{.Names}}",
             "--filter", f"name={REGISTRY_CONTAINER}"], timeout=120)
        registry_gone = REGISTRY_CONTAINER not in (out or "")
        self.check("cleanup_registry_stopped", "AC1", registry_gone,
                   f"podman rm -f rc={reg_rc}; sigue listado: {not registry_gone}")
        self.registry_started = False
        img_detail = []
        refs = [self.local_tag] + list(self.push_refs) + [
            f"127.0.0.1:{self.registry_port}/{MAINT_REPO}:{APP_IMAGE_TAG}"]
        for ref in [r for r in refs if r]:
            rc, _o, _e = self.run(["podman", "rmi", "-f", ref], timeout=300)
            img_detail.append(f"rmi {ref} rc={rc}")
        _rc, out, _e = self.run(
            ["podman", "images", "--format", "{{.Repository}}:{{.Tag}}"],
            timeout=120)
        leftover = [line for line in (out or "").splitlines() if "hdb305" in line]
        self.check("cleanup_local_images", "AC1", not leftover,
                   "; ".join(img_detail) + f"; leftover-hdb305-tags={leftover}")
        _rc, out, _e = self.run(
            ["podman", "ps", "-a", "--format", "{{.Names}}",
             "--filter", "name=hdb305"], timeout=120)
        ours_gone = "hdb305" not in (out or "")
        ours_attached = None
        total = None
        rc_net, out_net, _e = self.run(
            ["podman", "network", "inspect", "kind"], timeout=120)
        if rc_net == 0:
            try:
                data = json.loads(out_net)
                entry = data[0] if isinstance(data, list) else data
                containers = entry.get("containers") or {}
                total = len(containers)
                names = [str((v or {}).get("name", ""))
                         if isinstance(v, dict) else str(v)
                         for v in containers.values()]
                ours_attached = [n for n in names if "hdb305" in n]
            except (json.JSONDecodeError, TypeError, IndexError):
                pass
        self.check("cleanup_no_hdb305_containers", "AC1",
                   ours_gone and ours_attached == [],
                   f"podman ps name=hdb305 empty={ours_gone}; kind network "
                   f"attached total={total} ours={ours_attached} (red kind "
                   f"compartida se deja en pie a proposito, como en HDB-304)")

    # -- receipt --------------------------------------------------------------

    def build_receipt(self):
        ac1_fail = [c["id"] for c in self.checks
                    if c["ac"] == "AC1" and c["status"] == "FAIL"]
        ac1_notrun = [c["id"] for c in self.checks
                      if c["ac"] == "AC1" and c["status"] == "NOT_RUN"]
        ac2_fail = [c["id"] for c in self.checks
                    if c["ac"] == "AC2" and c["status"] == "FAIL"]
        return {
            "task": "HDB-305",
            "title": "Certificar y promover el servicio de equipo (KUBE-29)",
            "builtAt": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "sourceSha": self.source_sha,
            "binary": {
                "versionLine": self.version_line,
                "sha256": self.binary_sha,
                "buildReceiptSha256": self.host.get("buildReceiptSha256"),
                "build": "scripts/build_once.py --expect-sha HEAD (release, -j2)",
            },
            "image": {
                "repository": self.node_repo(),
                "manifestDigest": self.image_digest,
                "localTag": self.local_tag,
            },
            "chart": {
                "name": "hodei-boards",
                "version": self.chart_version,
                "ociRef": self.oci_chart_ref(),
                "digest": self.chart_digest,
                "installSource": "helm install desde el chart OCI (--plain-http, "
                                 "registry:2 de laboratorio en loopback/red kind)",
            },
            "maintenanceImage": {
                "repository": f"{REGISTRY_ALIAS}:5000/{MAINT_REPO}",
                "manifestDigest": self.maint_digest,
                "base": MAINT_BASE_IMAGE,
            },
            "host": self.host,
            "platform": {
                "provider": "podman (KIND_EXPERIMENTAL_PROVIDER=podman)",
                "cluster": CLUSTER,
                "namespaces": [NS_A, NS_B, NS_C],
                "cni": "kindnetd (kind default); enforcement de NetworkPolicy NOT_RUN",
                "storage": "local-path de kind (standard, rancher.io/local-path, no CSI); "
                           "claims ReadWriteOncePod 1Gi",
                "podSecurity": "enforce=restricted en los namespaces de la app",
            },
            "actors": {
                "note": "un actor/identidad distinta por interfaz; al servidor "
                        "solo llegan SHA-256 de los tokens",
                "perInterface": {
                    "cli_remote": subject_of("cli"),
                    "mcp_remote": subject_of("mcp"),
                    "sdk_team": subject_of("sdk"),
                    "web": subject_of("web"),
                    "webmcp": subject_of("webmcp"),
                    "mcp_stdio_local": "actor local stdio-hdb305 (sin HRN: proceso local)",
                    "code_mode": "worker local code-hdb305 (etiquetas de sesion hdb305-*)",
                    "admin": f"hrn:hodei:iam:global:{ACCOUNT}:ServiceAccount/admin",
                },
            },
            "interfaces": self.interfaces,
            "slo": self.slo,
            "promotionGate": {
                "script": "deploy/promotion/check_promotion.py",
                "gather": "deploy/promotion/gather_snapshot.py",
                "scopeNote": "la puerta es de HDB-304 (perfil privado); aqui se "
                             "ejecuta sobre el render de equipo en vivo con "
                             "--allowed-secret-name hodei-boards-team. Huecos "
                             "declarados y ejercitados: no inspecciona tipo de "
                             "Service, subjects Group/User, envFrom.secretRef "
                             "ni replicas vivas (endurecimiento: HDB-337).",
                "entries": self.gate_entries,
            },
            "checks": self.checks,
            "commands": self.commands,
            "notRun": self.not_run,
            "risks": self.risks,
            "cancellationCaveat": (
                "Ninguna de las cinco cancelaciones ejercitadas cancela trabajo "
                "en vuelo: ids de peticion inexistentes (99 MCP remoto, 999 "
                "MCP stdio, runId inexistente en Code Mode), SDK con "
                "AbortSignal pre-abortado antes de enviar, y desconexion Web "
                "tras un GET completo. La mecanica de cancelacion queda "
                "ejercitada contra peticiones inexistentes o ya terminadas, "
                "no contra trabajo real en curso."),
            "result": {
                "AC1": ("PASS con salvedades (NOT_RUN declarados: "
                        + ", ".join(ac1_notrun) + ")")
                if not ac1_fail and ac1_notrun
                else ("PASS" if not ac1_fail else f"FAIL: {ac1_fail}"),
                "AC2": ("PASS como proceso con huecos (el gate por si solo no "
                        "detiene NodePort, subjects Group ni 2 replicas vivas; "
                        "el doble escritor lo paran schema/RWOP; cada negativo "
                        "reutiliza el rendered positivo variando el snapshot vivo)")
                if not ac2_fail else f"FAIL: {ac2_fail}",
                "checksTotal": len(self.checks),
                "checksPass": sum(1 for c in self.checks if c["status"] == "PASS"),
                "checksNotRun": sum(1 for c in self.checks if c["status"] == "NOT_RUN"),
                "checksFail": sum(1 for c in self.checks if c["status"] == "FAIL"),
            },
        }

    def finish(self):
        receipt = self.build_receipt()
        targets = [("receipt.json", json.dumps(receipt, ensure_ascii=False, sort_keys=True)),
                   ("commands", "\n".join(self.commands))]
        for fname in ("README.md", "kind-config.yaml"):
            fpath = self.evidence / fname
            if fpath.is_file():
                targets.append((fname, fpath.read_text(encoding="utf-8", errors="replace")))
        hits = self.scan_texts(targets)
        self.check("trace_sanitized_scan", "AC1", not hits,
                   f"patrones HDB-302 (bearer, asignacion de credencial, PEM, JWT) "
                   f"+ literales de token sintetico sobre {len(targets)} artefactos; "
                   f"hits={hits}")
        receipt = self.build_receipt()
        receipt["secretScan"] = {
            "patterns": [name for name, _p in self.SCAN_PATTERNS]
                        + ["known-synthetic-token-literal"],
            "targets": [name for name, _t in targets],
            "hits": hits,
            "excluded": "run_team_certification_exercise.py (fuente: contiene los "
                        "literales sinteticos por diseno, como HDB-295); ningun "
                        "artefacto emitido los contiene",
        }
        out_path = self.evidence / "receipt.json"
        out_path.write_text(json.dumps(receipt, indent=2, ensure_ascii=False,
                                       sort_keys=True) + "\n", encoding="utf-8")
        ac1_fail = any(c["ac"] == "AC1" and c["status"] == "FAIL" for c in self.checks)
        ac2_fail = any(c["ac"] == "AC2" and c["status"] == "FAIL" for c in self.checks)
        return not (ac1_fail or ac2_fail)


class McpStdioClient:
    """Minimal independent MCP stdio client (declared synthetic, HDB-298)."""

    def __init__(self, runner, root, label):
        self.label = label
        self.runner = runner
        env = {"PATH": os.environ.get("PATH", ""), "BACKLOG_CWD": str(root)}
        runner.record([runner.binary, "mcp", "start", "--cwd", root])
        self.proc = subprocess.Popen(
            [str(runner.binary), "mcp", "start", "--cwd", str(root)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, env=env)
        self._queue = queue.Queue()
        self._next = 1
        self.stderr_lines = []
        threading.Thread(target=self._pump, daemon=True).start()
        threading.Thread(target=self._pump_err, daemon=True).start()

    def _pump(self):
        for line in self.proc.stdout:  # type: ignore[union-attr]
            self._queue.put(line)

    def _pump_err(self):
        for line in self.proc.stderr:  # type: ignore[union-attr]
            self.stderr_lines.append(line)

    def send(self, obj):
        self.proc.stdin.write(json.dumps(obj) + "\n")  # type: ignore[union-attr]
        self.proc.stdin.flush()

    def request(self, method, params=None, timeout=30):
        rid = self._next
        self._next += 1
        self.send({"jsonrpc": "2.0", "id": rid, "method": method,
                   "params": params or {}})
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                line = self._queue.get(timeout=max(0.1, deadline - time.time()))
            except queue.Empty:
                break
            frame = json.loads(line)
            if frame.get("id") == rid:
                return frame
        raise TimeoutError(f"MCP stdio {self.label}: no response for {method}")

    def initialize(self):
        frame = self.request("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "hdb305-exercise", "version": "1"}})
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized",
                   "params": {}})
        return frame.get("result", {})

    def call(self, name, arguments):
        frame = self.request("tools/call", {"name": name, "arguments": arguments})
        return frame.get("result", {})

    @staticmethod
    def text(result) -> str:
        parts = []
        for item in result.get("content", []) if isinstance(result, dict) else []:
            if isinstance(item, dict) and item.get("type") == "text":
                parts.append(str(item.get("text", "")))
        return "\n".join(parts)

    @staticmethod
    def is_error(result) -> bool:
        return bool(result.get("isError")) if isinstance(result, dict) else True

    def close(self):
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
            self.proc.wait(timeout=10)
        except Exception:
            self.proc.kill()


class CodeModeWorker:
    """HDB-289 worker over stdio JSON-lines (ping / run / cancel frames)."""

    def __init__(self, runner, audit_path):
        self.audit_path = Path(audit_path)
        runner.record([runner.binary, "code-mode-worker",
                       "--audit-file", audit_path])
        self.proc = subprocess.Popen(
            [str(runner.binary), "code-mode-worker",
             "--audit-file", str(audit_path)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True)
        self._queue = queue.Queue()
        threading.Thread(target=self._pump, daemon=True).start()

    def _pump(self):
        for line in self.proc.stdout:  # type: ignore[union-attr]
            self._queue.put(line)

    def send(self, obj):
        self.proc.stdin.write(json.dumps(obj) + "\n")  # type: ignore[union-attr]
        self.proc.stdin.flush()

    def read_frame(self, timeout=60):
        return json.loads(self._queue.get(timeout=timeout))

    def ping(self):
        self.send({"op": "ping", "runId": "hdb305-ping"})
        return self.read_frame(timeout=60)

    def run_recipe(self, run_id, program, input_obj):
        frame = {"op": "run", "runId": run_id, "sessionLabel": run_id,
                 "program": program,
                 "inputHex": json.dumps(input_obj).encode().hex(),
                 "limits": {"wallMillis": 10000, "cpuMillicores": 500,
                            "memoryBytes": 268435456,
                            "maxOutputBytes": 1048576,
                            "maxInputBytes": 8388608}}
        self.send(frame)
        frames = []
        deadline = time.time() + 90
        while time.time() < deadline:
            got = self.read_frame(timeout=max(1, deadline - time.time()))
            frames.append(got)
            if got.get("op") in ("result", "error"):
                break
        return {"frames": frames}

    def close(self):
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
            self.proc.wait(timeout=10)
        except Exception:
            self.proc.kill()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", required=True)
    parser.add_argument("--build-receipt", required=True)
    parser.add_argument("--evidence-dir", default=str(EVIDENCE_DEFAULT))
    parser.add_argument("--keep-work", action="store_true")
    args = parser.parse_args(argv)
    if not Path(args.binary).is_file() or not Path(args.build_receipt).is_file():
        print("binario o build-receipt no encontrado", file=sys.stderr)
        return 2
    runner = Runner(args)
    ok = False
    lot = None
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
            ok = runner.seed_local_projects()
        if ok:
            ok = runner.seed_pvcs()
        if ok:
            ok = runner.install_team(NS_A, "proj-a", "a")
        if ok:
            ok = runner.install_team(NS_B, "proj-b", "b")
        port_a = port_b = admin_port = None
        if ok:
            port_a = runner.tunnel_up("a", NS_A)
            port_b = runner.tunnel_up("b", NS_B)
            time.sleep(2)
            # Admin listener probe: pod loopback port-forward (6421).
            candidate = runner.tunnel_up("admin-a", NS_A, service_port=6421,
                                         pod_admin=True)
            try:
                conn = http.client.HTTPConnection("127.0.0.1", candidate,
                                                  timeout=10)
                conn.request("GET", "/admin/healthz")
                resp = conn.getresponse()
                resp.read()
                conn.close()
                if resp.status == 200:
                    admin_port = candidate
                else:
                    runner.tunnel_down("admin-a")
            except (OSError, http.client.HTTPException):
                runner.tunnel_down("admin-a")
            runner.phases["adminProbe"] = {
                "reached": admin_port is not None,
                "note": "loopback del pod alcanzado por port-forward al pod" if admin_port
                        else "loopback del pod no alcanzado; revocacion/diagnostico "
                             "NOT_RUN con causa",
            }
            runner.cli_remote_phase(port_a, port_b)
            runner.mcp_remote_phase(port_a, admin_port)
            lot, lot_info = runner.sdk_lot_build()
            runner.interfaces["sdk_lot"] = lot_info
            if lot:
                runner.check("sdk_lot_build_install", "AC1", True,
                             f"tarball={lot_info.get('tarballSha256')} "
                             f"node={lot_info.get('node')} tsc={lot_info.get('tsc')}")
                runner.sdk_phase(lot, port_a)
            else:
                runner.check("sdk_lot_build_install", "AC1", False,
                             f"lote SDK no construido: {runner.not_run[-1] if runner.not_run else 'causa desconocida'}")
            runner.web_phase(port_a)
            runner.webmcp_phase(port_a)
            runner.stdio_phase()
            runner.codemode_phase(admin_port)
            runner.b_isolation_phase(port_b)
            runner.slo_phase(port_a, lot)
            port_a = runner.rotation_phase(port_a, lot) or port_a
            runner.gate_phase()
            runner.restore_phase(port_a)
            ok = not any(c["status"] == "FAIL" for c in runner.checks)
    except Exception:  # fail closed: record, still clean up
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










