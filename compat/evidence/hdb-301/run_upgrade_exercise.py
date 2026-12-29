#!/usr/bin/env python3
"""Ephemeral Kubernetes chart upgrade/rollback rehearsal for HDB-301.

Reproducible live exercise built on the HDB-297 harness (kind
``hdb301`` on the Podman provider, local ``registry:2`` pushed by
digest, private Helm chart under PodSecurity ``restricted``,
port-forward tunnel) and the HDB-299 maintenance Job
(``deploy/backup-job/``: backup/restore/inspect with tar SHA-256,
manifest and SQLite integrity guards; AES-256-GCM encryption on
the exercise host).

Two laboratory builds share the build-once binary and source: they
differ only in appended OCI labels/env (``lab301.build`` /
``lab301.schema``, tail layers after the cached base layers), so
they are distinct images by manifest digest built in series,
never one image renamed. Both declare lab schema 1, the schema
the product actually has (the local SQLite store carries no
explicit schema-version marker: ``CREATE TABLE IF NOT EXISTS``
plus two in-place column migrations in
``crates/hodei-boards-store/src/sqlite/connection.rs``; evidence
records carry the strict ``EVIDENCE_SCHEMA_VERSION=1`` guard).
A third laboratory image ("bad") wraps the same binary in a
declared migration-guard simulator shell script that refuses to
start on a populated volume, fabricating the incompatible-schema
upgrade the product has no marker for; the mechanism is recorded
verbatim in the receipt.

Sequence: install N-1 (chart-created PVC, ``keep`` policy), seed
reference data and snapshot it, helm upgrade to N on the same PVC
(UID unchanged), verify content, helm rollback to the N-1
revision (image digest anterior verified), upgrade back to N,
stop the writer, back up (Job + host-side encryption), inspect
the original PVC, attempt the incompatible upgrade (helm --wait
must fail, guard in pod logs, service never ready), stop the
failed writer, prove the original PVC intact by inspection,
restore the backup to a NEW PVC with the HDB-299 restore Job,
deploy N on the restored claim, reconcile content before
accepting a new write, then helm uninstall and prove the
chart-created PVC and its data survive by inspection. Everything
created here is destroyed in cleanup (kind cluster ``hdb301``,
local registry, local image tags); the shared ``kind`` Podman
network is left in place with no container of this exercise
attached.

The binary must come from scripts/build_once.py (HDB-279):

  CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$PWD/target" \\
    python3 scripts/build_once.py \\
    --expect-sha "$(git rev-parse HEAD)" --receipt target/hdb279-receipt.json
  python3 compat/evidence/hdb-301/run_upgrade_exercise.py \\
    --binary target/x86_64-unknown-linux-gnu/release/hodei-boards \\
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
CLUSTER = "hdb301"
CONTEXT = f"kind-{CLUSTER}"
NODE_CONTAINER = f"{CLUSTER}-control-plane"
REGISTRY_CONTAINER = "hdb301-registry"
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
TASK_TITLE = "HDB-301 ensayo: tarea de referencia"
TASK2_TITLE = "HDB-301 ensayo: segunda tarea de referencia"
TASK3_TITLE = "HDB-301 ensayo: escritura tras restaurar"
CRITERION_TEXT = "La tarea de referencia se relee tras cada transicion"
EVIDENCE_PRODUCER = "hdb301-exercise"
CLAIM_ACTOR = "hdb301-agent"
GCM_AAD = b"hdb301-backup-v1"
MIN_MEM_AVAILABLE_KB = 20 * 1024 * 1024
TOKEN_RE = re.compile(r"__[A-Z0-9_]+__")
LAB_BAD_GUARD = "LAB301_SCHEMA_GUARD"


def load_volume_job_module():
    spec = importlib.util.spec_from_file_location(
        "hdb301_volume_job", JOB_DIR / "volume_job.py"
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


def canonical_sha(obj):
    payload = json.dumps(obj, sort_keys=True, ensure_ascii=False)
    return sha256_bytes(payload.encode("utf-8"))


def schema_keys(obj, path="$", found=None):
    """Collect every schemaVersion-like key/value pair (capped)."""
    if found is None:
        found = []
    if len(found) >= 40:
        return found
    if isinstance(obj, dict):
        for key in sorted(obj):
            value = obj[key]
            if "schema" in key.lower():
                found.append({"path": f"{path}.{key}", "value": value})
            schema_keys(value, f"{path}.{key}", found)
    elif isinstance(obj, list):
        for index, item in enumerate(obj[:20]):
            schema_keys(item, f"{path}[{index}]", found)
    return found


KIND_CONFIG = """kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
name: hdb301
networking:
  disableDefaultCNI: false
containerdConfigPatches:
- |-
  [plugins."io.containerd.grpc.v1.cri".registry.mirrors."registry:5000"]
    endpoint = ["http://registry:5000"]
"""

LAB_WRAPPER = """#!/bin/sh
# HDB-301 laboratory migration-guard simulator (NOT product code).
# The real binary is hodei-boards.real next to this wrapper. When
# the baked lab-schema marker declares an incompatible schema,
# refuse to start without touching the data volume; otherwise
# exec the real binary unchanged.
set -eu
MARKER=/usr/local/share/hodei-boards/lab-schema.txt
if grep -q '^status=incompatible' "$MARKER" 2>/dev/null; then
  echo "LAB301_SCHEMA_GUARD: laboratory build declares lab schema 2 (incompatible); data volume carries lab schema 1; refusing to start; volume untouched" >&2
  exit 1
fi
exec /usr/local/bin/hodei-boards.real "$@"
"""

LAB_SCHEMA_BAD = """labSchema=2
status=incompatible
build=hdb301-bad
note=Laboratory fabricated incompatibility for HDB-301 AC2. The product local SQLite store has no schema-version marker (sqlite/connection.rs CREATE TABLE IF NOT EXISTS plus column migrations); this marker is consumed only by the wrapper above, never by product code.
"""


class Runner:
    def __init__(self, args):
        self.args = args
        self.evidence = Path(args.evidence_dir)
        self.evidence.mkdir(parents=True, exist_ok=True)
        self.work = Path(tempfile.mkdtemp(prefix="hdb301-"))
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
        # label -> {localTag, pushRef, siblingRef, digest, labSchema, ...}
        self.builds = {}
        self.maint_digest = None
        self.push_refs = []
        self.task_id = None
        self.task2_id = None
        self.claim_response = None
        self.snapshot0 = None
        self.pvc_uid_orig = None
        self.pvc_volume_orig = None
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
        self.inspect_pre = None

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

    def helm(self, *args, timeout=600):
        return self.run(["helm", *args], timeout=timeout)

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
        self.binary_sha = sha256_file(self.args.binary)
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
            "binarySha256": self.binary_sha,
            "buildReceiptSha256": sha256_file(self.args.build_receipt),
        }
        chart_ok, chart_result = self.chart_validation()
        ok = (mem_kb is not None and mem_kb >= MIN_MEM_AVAILABLE_KB
              and chart_ok)
        detail = (
            f"MemAvailable={mem_kb} kB (threshold {MIN_MEM_AVAILABLE_KB}); "
            f"kind={self.host['kind']}; helm={self.host['helm']}; "
            f"podman={self.host['podman']}; "
            f"validate_chart rc={chart_result['rc']} "
            f"passed={chart_result['passed']} failed={chart_result['failed']}"
        )
        return self.check("host_probe", "AC1", ok, detail)

    def _host_crypto_version(self):
        try:
            import cryptography
            return cryptography.__version__
        except Exception as exc:
            return f"unavailable: {exc}"

    def chart_validation(self):
        """Run deploy/helm/validate_chart.py; record result, no check.

        The outcome is folded into host_probe (still 30 checks) and
        stored in the receipt (host.chartValidation and the top-level
        chartValidation field) with command and passed/failed counts,
        so a README citation of its result is backed by the receipt.
        """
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
            "outputTail": tail(combined, 600),
        }
        self.host["chartValidation"] = result
        ok = rc == 0 and result["failed"] == 0 and result["passed"] is not None
        return ok, result

    def schema_code_probe(self):
        """Locate the real schema versioning in the product code."""
        evidence_rs = REPO / "crates/hodei-boards-core/src/evidence.rs"
        sqlite_conn = REPO / "crates/hodei-boards-store/src/sqlite/connection.rs"
        pg_migrate = REPO / "crates/hodei-boards-store/src/postgres/migrate.rs"
        ev_text = evidence_rs.read_text(encoding="utf-8")
        sq_text = sqlite_conn.read_text(encoding="utf-8")
        pg_text = pg_migrate.read_text(encoding="utf-8")
        chart_values = REPO / "deploy/helm/hodei-boards/values.yaml"
        values_text = chart_values.read_text(encoding="utf-8")

        def const_value(text, name):
            match = re.search(rf"pub const {name}[^=]*=\s*([^;]+);", text)
            return match.group(1).strip() if match else None

        # Derive postgres use by the deployed private profile from
        # the chart values actually deployed: chart_argv() sets no
        # postgres.* overrides, so the deployed values are the
        # values.yaml defaults (profile, capabilities and postgres
        # blocks). Fail closed (None) if any key cannot be located.
        def yaml_bool(pattern):
            found = re.search(pattern, values_text, re.M)
            return (found.group(1).lower() == "true") if found else None

        profile_match = re.search(r"^profile:\s*(\S+)", values_text, re.M)
        deployed_profile = profile_match.group(1) if profile_match else None
        hosted_pg = yaml_bool(r"hostedPostgresServer:\s*(\w+)")
        pg_enabled = yaml_bool(r"^postgres:\s*\n\s+enabled:\s*(\w+)")
        if deployed_profile == "private" and hosted_pg is not None \
                and pg_enabled is not None:
            postgres_used = bool(pg_enabled or hosted_pg)
            postgres_source = (
                f"derived from deploy/helm/hodei-boards/values.yaml "
                f"(sha256={sha256_file(chart_values)}): "
                f"profile={deployed_profile} "
                f"capabilities.hostedPostgresServer={hosted_pg} "
                f"postgres.enabled={pg_enabled}; chart_argv passes no "
                f"postgres.* override, so these defaults are the "
                f"deployed private-profile values")
        else:
            postgres_used = None
            postgres_source = (
                f"INCONCLUSIVE from deploy/helm/hodei-boards/values.yaml "
                f"(sha256={sha256_file(chart_values)}): "
                f"profile={deployed_profile!r} "
                f"hostedPostgresServer={hosted_pg!r} "
                f"postgres.enabled={pg_enabled!r}")

        probe = {
            "evidenceSchemaVersion": const_value(ev_text, "EVIDENCE_SCHEMA_VERSION"),
            "evidenceFile": "crates/hodei-boards-core/src/evidence.rs",
            "evidenceFileSha256": sha256_file(evidence_rs),
            "sqliteUserVersionMarkerPresent": "user_version" in sq_text,
            "sqliteCreateTableIfNotExists": sq_text.count("CREATE TABLE IF NOT EXISTS"),
            "sqliteColumnMigrations": sorted(set(re.findall(
                r"fn (migrate_[a-z_]+)", sq_text))),
            "sqliteFile": "crates/hodei-boards-store/src/sqlite/connection.rs",
            "sqliteFileSha256": sha256_file(sqlite_conn),
            "postgresCurrentSchemaVersion": const_value(
                pg_text, "CURRENT_SCHEMA_VERSION"),
            "postgresUsedByPrivateProfile": postgres_used,
            "postgresUsedByPrivateProfileSource": postgres_source,
            "chartValuesFile": "deploy/helm/hodei-boards/values.yaml",
            "chartValuesSha256": sha256_file(chart_values),
            "deployedProfileFromChartValues": deployed_profile,
            "postgresEnabledInChartValues": pg_enabled,
            "capabilitiesHostedPostgresServer": hosted_pg,
            "mechanism": (
                "Local (private profile) store: SQLite with NO explicit "
                "schema-version marker (no PRAGMA user_version); schema is "
                "CREATE TABLE IF NOT EXISTS plus two in-place column "
                "migrations (writer_leases.lease_expires_at_unix, "
                "operations.payload). Evidence records carry a strict "
                "EVIDENCE_SCHEMA_VERSION=1 equality guard. The Postgres "
                "store (CURRENT_SCHEMA_VERSION=2, newer-than-build refuses) "
                "is not wired into the private profile. N-1 and N share "
                "this schema by construction (same binary); the lab "
                "schema labels (1 compatible / 2 incompatible) are a "
                "laboratory declaration consumed only by the wrapper in "
                "the bad image."
            ),
        }
        self.host["schemaCodeProbe"] = probe
        ok = (
            probe["evidenceSchemaVersion"] == "1"
            and probe["sqliteUserVersionMarkerPresent"] is False
            and probe["sqliteCreateTableIfNotExists"] >= 10
            and probe["postgresCurrentSchemaVersion"] == "2"
            and probe["postgresUsedByPrivateProfile"] is False
        )
        return self.check(
            "schema_mechanism_identified", "AC1", ok,
            f"EVIDENCE_SCHEMA_VERSION={probe['evidenceSchemaVersion']}; "
            f"sqlite user_version marker present="
            f"{probe['sqliteUserVersionMarkerPresent']} "
            f"CREATE-IF-NOT-EXISTS tables={probe['sqliteCreateTableIfNotExists']} "
            f"column-migrations={probe['sqliteColumnMigrations']}; "
            f"postgres CURRENT_SCHEMA_VERSION="
            f"{probe['postgresCurrentSchemaVersion']} "
            f"usedByPrivateProfile={probe['postgresUsedByPrivateProfile']} "
            f"(derived: profile={deployed_profile} "
            f"hostedPostgresServer={hosted_pg} "
            f"postgres.enabled={pg_enabled}; source recorded in "
            f"receipt codeProbe); mechanism recorded in receipt host probe")

    # -- build, registry, cluster ----------------------------------------

    def _stage_common(self, stage):
        for src, name in (
            (REPO / "deploy/oci/entrypoint.sh", "entrypoint.sh"),
            (REPO / "LICENSE", "LICENSE"),
            (REPO / "crates/hodei-boards/assets/web/NOTICE.md", "NOTICE-web.md"),
            (REPO / "crates/hodei-boards/assets/web/Geist-OFL.txt", "Geist-OFL.txt"),
        ):
            shutil.copy2(src, stage / name)

    def build_images(self):
        """Build N-1, N and BAD in series from the same binary.

        Differentiation is an appended tail layer (LABEL/ENV after
        every cached base layer), so the three images are distinct
        manifests without re-running the expensive base steps and
        without pretending the binary differs.
        """
        rev12 = (self.source_sha or "unknown")[:12]
        base_docker = (REPO / "deploy/oci/Dockerfile").read_text(encoding="utf-8")
        specs = [
            ("nminus1", "nminus1", "1", "compatible", False),
            ("n", "n", "1", "compatible", False),
            ("bad", "bad-incompatible", "2", "incompatible", True),
        ]
        details = []
        ok = True
        for label, build_name, lab_schema, compat, is_bad in specs:
            stage = Path(tempfile.mkdtemp(prefix="hdb301-oci-stage-"))
            try:
                docker_tail = (
                    "\n# HDB-301 laboratory differentiation (appended tail "
                    "layer; base layers identical to deploy/oci/Dockerfile).\n"
                    f'LABEL lab301.build="{build_name}" '
                    f'lab301.schema="{lab_schema}" '
                    f'lab301.compatible="{compat}"\n'
                    f"ENV HODEI_BOARDS_LAB_BUILD={build_name} "
                    f"HODEI_BOARDS_LAB_SCHEMA={lab_schema}\n"
                )
                docker = base_docker
                if is_bad:
                    shutil.copy2(self.args.binary, stage / "hodei-boards.real")
                    wrapper = stage / "hodei-boards"
                    wrapper.write_text(LAB_WRAPPER, encoding="utf-8")
                    wrapper.chmod(0o755)
                    (stage / "lab-schema.txt").write_text(
                        LAB_SCHEMA_BAD, encoding="utf-8")
                    needle = "COPY hodei-boards /usr/local/bin/hodei-boards\n"
                    if needle not in docker:
                        details.append(f"{label}: Dockerfile needle missing")
                        ok = False
                        continue
                    docker = docker.replace(
                        needle,
                        needle
                        + "COPY hodei-boards.real /usr/local/bin/hodei-boards.real\n"
                        + "COPY lab-schema.txt "
                          "/usr/local/share/hodei-boards/lab-schema.txt\n",
                    )
                else:
                    shutil.copy2(self.args.binary, stage / "hodei-boards")
                self._stage_common(stage)
                docker += docker_tail
                (self.evidence / f"Dockerfile.lab301-{label}.txt").write_text(
                    docker, encoding="utf-8")
                (stage / "Dockerfile.lab301").write_text(
                    docker, encoding="utf-8")
                local_tag = f"localhost/hodei-boards:hdb301-{label}-{rev12}"
                rc, _out, err = self.run([
                    "podman", "build", "-f", str(stage / "Dockerfile.lab301"),
                    "--build-arg", "HODEI_BOARDS_VERSION=0.1.0",
                    "--build-arg", f"SOURCE_REVISION={rev12}",
                    "--pull=never", "-t", local_tag, str(stage),
                ], timeout=900)
                entry = {
                    "label": label,
                    "labBuild": build_name,
                    "labSchema": lab_schema,
                    "compatible": compat == "compatible",
                    "localTag": local_tag,
                    "sourceSha": self.source_sha,
                    "binarySha256": self.binary_sha,
                    "dockerfileEvidence": f"Dockerfile.lab301-{label}.txt",
                    "buildRc": rc,
                }
                if is_bad:
                    entry["wrapper"] = (
                        "shell wrapper at /usr/local/bin/hodei-boards "
                        "execs hodei-boards.real unless baked "
                        "/usr/local/share/hodei-boards/lab-schema.txt "
                        "declares status=incompatible (LAB301_SCHEMA_GUARD); "
                        "laboratory simulator, not product code")
                    entry["realBinarySha256"] = self.binary_sha
                self.builds[label] = entry
                details.append(f"{label} rc={rc} tag={local_tag} err={tail(err)}")
                ok = ok and rc == 0
            finally:
                shutil.rmtree(stage, ignore_errors=True)
        return self.check(
            "lab_builds_built", "AC1", ok,
            "serial podman builds (--pull=never) from the same build-once "
            "binary; differentiation = appended lab301 LABEL/ENV tail "
            f"(+ wrapper/marker for bad); binarySha256={self.binary_sha}; "
            + "; ".join(details))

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

    def _push(self, local_tag, repo, tag):
        env_extra = self._registries_conf_env()
        push_ref = f"127.0.0.1:{self.registry_port}/{repo}:{tag}"
        sibling_ref = f"{REGISTRY_ALIAS}:5000/{repo}:{tag}"
        self.push_refs += [push_ref, sibling_ref]
        self.run(["podman", "tag", local_tag, push_ref], timeout=120)
        rc, _out, err = self.run(
            ["podman", "push", "--tls-verify=false", push_ref],
            timeout=900, env_extra=env_extra)
        digest = self._registry_digest(repo, tag) if rc == 0 else None
        return rc, push_ref, sibling_ref, digest, tail(err)

    def push_images(self):
        details = []
        ok = True
        for label in ("nminus1", "n", "bad"):
            entry = self.builds.get(label) or {}
            tag = f"hdb301-{label}"
            rc, push_ref, sibling_ref, digest, err = self._push(
                entry.get("localTag", ""), REGISTRY_REPO, tag)
            entry.update({
                "pushRef": push_ref,
                "nodeRef": f"{REGISTRY_ALIAS}:5000/{REGISTRY_REPO}@{digest}"
                           if digest else "",
                "manifestDigest": digest,
                "pushRc": rc,
            })
            self.builds[label] = entry
            details.append(f"{label} rc={rc} digest={digest} err={err}")
            ok = ok and rc == 0 and bool(digest)
        # Maintenance image (python:3.12-slim) by digest, as in HDB-299.
        rc_exists, _o, _e = self.run(
            ["podman", "image", "exists", MAINT_BASE_IMAGE], timeout=120)
        maint_detail = ""
        if rc_exists != 0:
            rc_pull, _o2, err2 = self.run(
                ["podman", "pull", MAINT_BASE_IMAGE], timeout=900)
            maint_detail = f"pull rc={rc_pull} err={tail(err2)}; "
            ok = ok and rc_pull == 0
        if rc_exists == 0 or ok:
            rc_m, _pr, _sr, digest_m, err_m = self._push(
                MAINT_BASE_IMAGE, MAINT_REPO, "hdb301")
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
        digests = [self.builds[k].get("manifestDigest") for k in
                   ("nminus1", "n", "bad")]
        distinct = len(set(digests)) == 3 and all(digests)
        return self.check(
            "lab_images_pushed_distinct_digests", "AC1", ok and distinct,
            f"app digests pairwise-distinct={distinct} {digests}; "
            f"{maint_detail}; " + "; ".join(details))

    def maint_image_ref(self):
        return f"{REGISTRY_ALIAS}:5000/{MAINT_REPO}@{self.maint_digest}"

    def image_ref(self, label):
        digest = (self.builds.get(label) or {}).get("manifestDigest")
        return f"{REGISTRY_ALIAS}:5000/{REGISTRY_REPO}@{digest}" if digest else ""

    # -- application under the chart -------------------------------------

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
        self.commands.append(
            f"kubectl --context {CONTEXT} port-forward -n {APP_NS} "
            f"svc/{FULLNAME} {self.tunnel_port}:6420 (detached; /readyz gated)")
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

    def chart_argv(self, verb, label, bootstrap, existing_claim=None,
                   extra_sets=None, wait=False, timeout_s=None):
        argv = [verb, RELEASE, str(REPO / "deploy/helm/hodei-boards"),
                "-n", APP_NS,
                "--set", f"image.repository={REGISTRY_ALIAS}:5000/{REGISTRY_REPO}",
                "--set-string",
                f"image.digest={self.builds[label]['manifestDigest']}",
                "--set", f"bootstrap={str(bootstrap).lower()}"]
        if existing_claim:
            argv += ["--set", f"persistence.existingClaim={existing_claim}"]
        for item in extra_sets or []:
            argv += ["--set", item]
        if wait:
            argv += ["--wait", f"--timeout={timeout_s}s"]
        return argv

    def install_nminus1(self):
        self.kubectl("create", "ns", APP_NS, timeout=120)
        self.kubectl(
            "label", "ns", APP_NS,
            "pod-security.kubernetes.io/enforce=restricted",
            "pod-security.kubernetes.io/audit=restricted",
            "pod-security.kubernetes.io/warn=restricted", timeout=120)
        rc, out, err = self.helm(
            *self.chart_argv("install", "nminus1", True), timeout=600)
        if rc != 0:
            return self.check("install_nminus1_ready", "AC1", False,
                              f"helm install rc={rc} out={tail(out)} err={tail(err)}")
        ready, rdetail = self.rollout_ready()
        info = self.pvc_info(ORIG_CLAIM) or {}
        self.pvc_uid_orig = info.get("uid")
        self.pvc_volume_orig = info.get("volume")
        keep = (info.get("annotations") or {}).get("helm.sh/resource-policy")
        image = self.deployment_image()
        self.phases["install_nminus1"] = {
            "deploymentImage": image, "pvc": info,
            "helmRevision": self.helm_history_text(),
        }
        ok = ready and keep == "keep" and bool(self.pvc_uid_orig) \
            and image == self.image_ref("nminus1")
        return self.check(
            "install_nminus1_ready", "AC1", ok,
            f"helm install N-1 rc={rc}; rollout {rdetail}; "
            f"image={image} expected={self.image_ref('nminus1')}; "
            f"pvc={ORIG_CLAIM} uid={self.pvc_uid_orig} "
            f"volume={self.pvc_volume_orig} phase={info.get('phase')} "
            f"modes={info.get('accessModes')} sc={info.get('storageClass')} "
            f"helm.sh/resource-policy={keep!r}")

    def helm_history_text(self):
        _rc, out, _e = self.helm("history", RELEASE, "-n", APP_NS, timeout=120)
        return " | ".join(out.strip().splitlines())

    def _capabilities_probe(self, details):
        status, body = self.http_tunnel("GET", "/api/capabilities")
        caps = {}
        keys = []
        if status == 200:
            try:
                caps = json.loads(body)
                keys = schema_keys(caps)
            except json.JSONDecodeError:
                caps = {}
        details.append(f"GET /api/capabilities={status} schema-keys={keys}")
        return caps, keys

    def seed_and_snapshot(self):
        if not self.tunnel_up():
            return self.check("seed_snapshot_nminus1", "AC1", False,
                              "port-forward did not reach /readyz; "
                              + self.tunnel_diag())
        confirmed = []
        details = []
        ok = True
        try:
            status, body = self.http_tunnel("GET", "/healthz")
            ok = ok and status == 200
            details.append(f"GET /healthz={status}")
            caps, cap_keys = self._capabilities_probe(details)
            status, body = self.http_tunnel("POST", "/api/tasks", {
                "title": TASK_TITLE,
                "description": "Creada en N-1 en el ensayo HDB-301",
                "acceptanceCriteriaItems": [{"text": CRITERION_TEXT, "checked": False}],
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
                    "criterionIndex": 1,
                    "result": "pass",
                    "producer": EVIDENCE_PRODUCER,
                    "method": "ensayo kind HDB-301 actualizacion y rollback",
                    "note": "Evidencia registrada en N-1 antes del upgrade",
                    "codeRevision": (self.source_sha or "")[:12],
                })
            ok = ok and status == 200
            confirmed.append({"op": "evidence_add", "id": self.task_id,
                              "at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                              "status": status})
            details.append(f"POST evidence={status} body={tail(body, 160)}")
            status, body = self.http_tunnel(
                "POST", f"/api/tasks/{self.task_id}/claim",
                {"actor": CLAIM_ACTOR, "leaseTtlSeconds": 3600})
            claim_ok = status == 200
            self.claim_response = json.loads(body) if claim_ok else None
            ok = ok and claim_ok
            confirmed.append({"op": "claim", "id": self.task_id,
                              "at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                              "status": status})
            details.append(f"POST claim={status} body={tail(body, 220)}")
            status, body = self.http_tunnel("POST", "/api/tasks", {
                "title": TASK2_TITLE,
                "description": "Segunda tarea de referencia sembrada en N-1",
            })
            created2 = status in (200, 201)
            self.task2_id = find_task_id(json.loads(body)) if created2 else None
            ok = ok and created2 and bool(self.task2_id)
            confirmed.append({"op": "create_task_2", "id": self.task2_id,
                              "at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                              "status": status})
            details.append(f"POST /api/tasks#2={status} id={self.task2_id}")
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
            self.snapshot0 = snap
            self.host["confirmedWrites"] = confirmed
            self.phases["nminus1_seeded"] = {
                "snapshotSha256": canonical_sha(snap),
                "capabilitiesSchemaKeys": cap_keys,
                "deploymentImage": self.deployment_image(),
            }
        except (OSError, http.client.HTTPException, json.JSONDecodeError) as exc:
            ok = False
            details.append(f"exception={exc!r}")
        finally:
            self.tunnel_down()
        if ok and self.task_id:
            pod = self.app_pod_name()
            demo_cmd = (
                "cd /var/lib/hodei-boards && hodei-boards task execution demo "
                f"{self.task_id} --criterion 1 --actor hdb301-exercise"
            )
            rc_demo, out_demo, err_demo = self.kubectl(
                "exec", f"pod/{pod}", "-n", APP_NS, "--",
                "sh", "-c", demo_cmd, timeout=300)
            demo_ok = rc_demo == 0 and '"ok": true' in out_demo
            ok = ok and demo_ok
            details.append(
                f"exec demo rc={rc_demo} ok-json={demo_ok} out={tail(out_demo, 200)} "
                f"err={tail(err_demo, 200)}")
        return self.check("seed_snapshot_nminus1", "AC1", ok,
                          "; ".join(details))

    def verify_content(self, phase):
        """Tunnel re-read vs snapshot0; records the phase snapshot.

        Returns (ok, detail). Callers wrap it in their own check.
        """
        if not self.tunnel_up():
            return False, ("port-forward did not reach /readyz; "
                           + self.tunnel_diag())
        mismatches = []
        details = []
        ok = True
        snap = {}
        try:
            _caps, cap_keys = self._capabilities_probe(details)
            pre1 = (self.snapshot0.get("task1") or {})
            status, body = self.http_tunnel("GET", f"/api/tasks/{self.task_id}")
            post1 = json.loads(body) if status == 200 else {}
            snap["task1"] = post1
            ok = ok and status == 200
            for key in ("id", "title", "description", "status",
                        "acceptanceCriteriaItems", "definitionOfDoneItems",
                        "labels", "assignee"):
                if key in pre1 and pre1.get(key) != post1.get(key):
                    mismatches.append(
                        f"task1.{key}: pre={pre1.get(key)!r} post={post1.get(key)!r}")
            details.append(f"GET task1={status} field-mismatches={mismatches}")
            for key, path in (
                ("task2", f"/api/tasks/{self.task2_id}"),
                ("evidence", f"/api/tasks/{self.task_id}/evidence"),
                ("eligibility", f"/api/tasks/{self.task_id}/eligibility"),
            ):
                st, bd = self.http_tunnel("GET", path)
                ok = ok and st == 200
                snap[key] = json.loads(bd) if st == 200 else None
                details.append(f"GET {key}={st}")
            ev_body = json.dumps(snap.get("evidence"))
            evidence_ok = (
                EVIDENCE_PRODUCER in ev_body
                and CRITERION_TEXT in ev_body
                and '"pass"' in ev_body
            )
            ok = ok and evidence_ok
            details.append(
                f"evidence producer+pass+criterion={evidence_ok} "
                f"body={tail(ev_body, 300)}")
            elig = snap.get("eligibility") or {}
            seeded = self.claim_response or {}
            claim_ok = (
                elig.get("claimHolderSubject") == seeded.get("holderSubject")
                and elig.get("claimGeneration") == seeded.get("generation")
                and bool(elig.get("claimHolderSubject"))
            )
            ok = ok and claim_ok
            details.append(
                f"eligibility holder={elig.get('claimHolderSubject')!r} "
                f"(seeded {seeded.get('holderSubject')!r}) generation="
                f"{elig.get('claimGeneration')} "
                f"(seeded {seeded.get('generation')}) "
                f"claimState={elig.get('claimState')} match={claim_ok}")
            task2 = snap.get("task2") or {}
            task2_ok = task2.get("id") == self.task2_id \
                and TASK2_TITLE in json.dumps(task2)
            ok = ok and task2_ok
            details.append(f"task2 id+title={task2_ok}")
        except (OSError, http.client.HTTPException, json.JSONDecodeError) as exc:
            ok = False
            details.append(f"exception={exc!r} {self.tunnel_diag()}")
        finally:
            self.tunnel_down()
        full_match = snap == {k: v for k, v in (self.snapshot0 or {}).items()
                              if k != "claim"} or canonical_sha(snap) == \
            canonical_sha({k: v for k, v in (self.snapshot0 or {}).items()
                           if k != "claim"})
        self.phases[phase] = {
            "snapshotSha256": canonical_sha(snap),
            "snapshot0Sha256ExcludingClaim": canonical_sha(
                {k: v for k, v in (self.snapshot0 or {}).items() if k != "claim"}),
            "fullSnapshotEqual": full_match,
            "capabilitiesSchemaKeys": cap_keys if 'cap_keys' in dir() else [],
            "deploymentImage": self.deployment_image(),
            "fieldMismatches": mismatches,
        }
        details.append(f"fullSnapshotEqual={full_match}")
        return ok and not mismatches and full_match, "; ".join(details)

    def _same_pvc(self):
        info = self.pvc_info(ORIG_CLAIM) or {}
        same = info.get("uid") == self.pvc_uid_orig \
            and info.get("volume") == self.pvc_volume_orig
        return same, info

    def upgrade_to_n(self, check_id):
        rc, out, err = self.helm(
            *self.chart_argv("upgrade", "n", False,
                             extra_sets=["resources.limits.memory=768Mi"]),
            timeout=600)
        if rc != 0:
            return self.check(check_id, "AC1", False,
                              f"helm upgrade rc={rc} out={tail(out)} err={tail(err)}")
        ready, rdetail = self.rollout_ready()
        same, info = self._same_pvc()
        image = self.deployment_image()
        self.phases[check_id] = {
            "deploymentImage": image, "pvc": info,
            "helmHistory": self.helm_history_text(),
        }
        ok = ready and same and image == self.image_ref("n")
        return self.check(
            check_id, "AC1", ok,
            f"helm upgrade to N rc={rc}; rollout {rdetail}; "
            f"image={image} expected={self.image_ref('n')}; "
            f"same PVC (uid+volume unchanged)={same} uid={info.get('uid')} "
            f"volume={info.get('volume')}")

    def rollback_to_nminus1(self):
        history_before = self.helm_history_text()
        rc, out, err = self.helm(
            "rollback", RELEASE, "1", "-n", APP_NS,
            "--wait", "--timeout=300s", timeout=600)
        if rc != 0:
            return self.check(
                "rollback_to_nminus1_digest", "AC1", False,
                f"helm rollback to revision 1 rc={rc} out={tail(out)} "
                f"err={tail(err)} history-before={history_before}")
        ready, rdetail = self.rollout_ready()
        same, info = self._same_pvc()
        image = self.deployment_image()
        self.phases["rollback_to_nminus1"] = {
            "deploymentImage": image, "pvc": info,
            "helmHistory": self.helm_history_text(),
            "historyBefore": history_before,
        }
        ok = ready and same and image == self.image_ref("nminus1")
        return self.check(
            "rollback_to_nminus1_digest", "AC1", ok,
            f"helm rollback boards 1 --wait rc={rc} out={tail(out)}; "
            f"rollout {rdetail}; deployment image={image} "
            f"anterior-digest={self.image_ref('nminus1')} match="
            f"{image == self.image_ref('nminus1')}; same PVC={same} "
            f"uid={info.get('uid')}")

    # -- maintenance Job plumbing (HDB-299 mechanism) ---------------------

    def scale_to_zero(self, check_id):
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
        ok = rc == 0 and gone
        return self.check(
            check_id, "AC2", ok,
            f"scale rc={rc} err={tail(err)}; app_pod={self.app_pod_name()!r}; "
            f"replicas={self.deployment_claim()[1]}")

    def ensure_scripts_configmap(self):
        # Name fixed by deploy/backup-job/volume-jobs.yaml template.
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
        return True, "applied; binds on first consumer (WaitForFirstConsumer)"

    # -- backup (before the controlled failure) ---------------------------

    def backup_phase(self):
        ok_cm, cm_detail = self.ensure_scripts_configmap()
        if not ok_cm:
            return self.check("backup_job_complete", "AC2", False,
                              f"configmap: {cm_detail}")
        ok_apply, detail = self.render_and_apply_job(
            "hdb301-backup", ORIG_CLAIM, True,
            ["--mode", "backup", "--src", "/data", "--scratch", "/scratch"])
        if not ok_apply:
            return self.check("backup_job_complete", "AC2", False,
                              f"apply failed: {detail}")
        pod, phase = self.wait_job_pod_running("hdb301-backup")
        if not pod:
            self.delete_job("hdb301-backup")
            return self.check("backup_job_complete", "AC2", False,
                              f"no job pod (phase={phase})")
        line, logs = self.wait_log_line(pod, "BACKUP_READY")
        if line is None:
            diag = self.pod_diagnostics(pod)
            self.delete_job("hdb301-backup")
            return self.check("backup_job_complete", "AC2", False,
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
                code = self.wait_job_done("hdb301-backup", pod)
        self.delete_job("hdb301-backup")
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
            (self.work / "backup.tar.gz").write_bytes(tar_out)
            self.host["backup"] = {
                "tarSha256": announced,
                "tarBytes": len(tar_out),
                "manifestFiles": summary.get("manifestFiles"),
                "jobPod": pod,
            }
        err_text = tar_err.decode(errors="replace") if isinstance(tar_err, bytes) else tar_err
        return self.check(
            "backup_job_complete", "AC2", ok,
            f"pod={pod} BACKUP_READY sha256={announced}; extracted-bytes={len(tar_out)} "
            f"extracted-sha256={extracted_sha} match={extracted_sha == announced}; "
            f"summary={summary}; release-touch={touch_ok}({touch_err}) job-exit={code} "
            f"exec-rc={rc} err={tail(err_text)}")

    def db_schema_fingerprint(self, db_path):
        conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
        try:
            user_version = conn.execute("PRAGMA user_version").fetchone()[0]
            tables = [r[0] for r in conn.execute(
                "SELECT name FROM sqlite_master WHERE type='table' "
                "ORDER BY name").fetchall()]
            columns = {}
            lines = [f"user_version={user_version}"]
            for table in tables:
                cols = conn.execute(f"PRAGMA table_info({table})").fetchall()
                columns[table] = [f"{c[1]}:{c[2]}" for c in cols]
                lines.append(f"{table}=" + ",".join(columns[table]))
            return {
                "userVersion": user_version,
                "tables": tables,
                "columnsByTable": columns,
                "fingerprintSha256": sha256_bytes(
                    "\n".join(lines).encode("utf-8")),
            }
        finally:
            conn.close()

    def host_verify_and_encrypt(self):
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
            fingerprint = (self.db_schema_fingerprint(db_path)
                           if db_path.is_file() else None)
        except Exception as exc:
            return self.check("backup_encrypted_hostside", "AC2", False,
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
            and fingerprint is not None
        )
        self.host["encryption"] = {
            "mechanism": "AES-256-GCM host-side (python cryptography AESGCM) "
                         "after host manifest verification; ephemeral 32-byte "
                         "key generated in the exercise host process, never "
                         "sent to the cluster; nonce 12 bytes prepended; "
                         "AAD=b'hdb301-backup-v1'",
            "inJobEncryption": "NOT_RUN: python:3.12-slim carries no cryptography "
                               "module; tar crossed to the host in clear over "
                               "local kubectl exec (same boundary as HDB-299)",
            "keySha256Fingerprint": self.key_fingerprint,
            "ciphertextSha256": self.enc_sha,
            "ciphertextBytes": len(self.enc_bytes),
            "plaintextTarSha256": self.tar_sha,
            "plaintextTarBytes": len(self.tar_bytes),
        }
        self.host["dbSchemaFingerprintPreFailure"] = fingerprint
        return self.check(
            "backup_encrypted_hostside", "AC2", ok,
            f"manifest-files={len(manifest['files'])} sqlite-integrity={integrity} "
            f"task1={self.task1_rel} sha={self.task1_staged_sha} "
            f"evidence={self.evidence_rel} sha={self.evidence_staged_sha} "
            f"journal-ops={ops.get('count')} maxSeq={ops.get('maxSeq')} "
            f"audit={audit.get('count')} maxSeq={audit.get('maxSeq')}; "
            f"db user_version={fingerprint['userVersion'] if fingerprint else '?'} "
            f"tables={fingerprint['tables'] if fingerprint else '?'} "
            f"schema-fingerprint={fingerprint['fingerprintSha256'] if fingerprint else '?'}; "
            f"AES-256-GCM ciphertext-sha256={self.enc_sha} bytes={len(self.enc_bytes)} "
            f"key-fingerprint={self.key_fingerprint} roundtrip={roundtrip_ok}")

    def decrypt_backup(self, enc_bytes):
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM
        return AESGCM(self.key).decrypt(enc_bytes[:12], enc_bytes[12:], GCM_AAD)

    def _inspect_compare(self, inspected):
        """Compare an inspect dump against backup hashes/journal."""
        files = {f["path"]: f["sha256"] for f in inspected.get("files") or []}
        journal = inspected.get("journal") or {}
        pre = self.dump_pre or {}
        task_ok = files.get(self.task1_rel) == self.task1_staged_sha
        evidence_ok = files.get(self.evidence_rel) == self.evidence_staged_sha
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
        return files, task_ok, evidence_ok, journal_ok

    def inspect_original_before_failure(self):
        inspected, insp_err = self.run_inspect(
            ORIG_CLAIM, "hdb301-inspect-pre")
        if inspected is None:
            return self.check("inspect_original_before_failure", "AC2", False,
                              f"inspect failed: {insp_err}")
        self.inspect_pre = inspected
        files, task_ok, evidence_ok, journal_ok = self._inspect_compare(inspected)
        self.phases["inspect_pre"] = {
            "files": len(files),
            "task1Sha256": files.get(self.task1_rel),
            "evidenceSha256": files.get(self.evidence_rel),
            "journalOperations": (inspected.get("journal") or {}).get("operations"),
        }
        return self.check(
            "inspect_original_before_failure", "AC2",
            task_ok and evidence_ok and journal_ok,
            f"inspect {ORIG_CLAIM} files={len(files)} task1-match={task_ok} "
            f"evidence-match={evidence_ok} journal-match={journal_ok} "
            f"err={insp_err!r}")

    def attempt_incompatible_upgrade(self):
        rc, out, err = self.helm(
            *self.chart_argv("upgrade", "bad", False, wait=True, timeout_s=150),
            timeout=400)
        helm_failed = rc != 0
        # Pod logs must carry the laboratory guard refusal.
        pod = self.app_pod_name()
        logs = ""
        if pod:
            _r, out_l, _e = self.kubectl(
                "logs", f"pod/{pod}", "-n", APP_NS, timeout=120, record=False)
            logs = out_l or ""
            if LAB_BAD_GUARD not in logs:
                _r, out_p, _e = self.kubectl(
                    "logs", f"pod/{pod}", "-n", APP_NS, "--previous",
                    timeout=120, record=False)
                logs += "\n" + (out_p or "")
        guard = LAB_BAD_GUARD in logs
        image = self.deployment_image()
        # Readiness: deployment must have zero available replicas and
        # the tunnel must never reach /readyz (no ambiguous service).
        _r, gout, _e = self.kubectl(
            "get", "deployment", FULLNAME, "-n", APP_NS,
            "-o", "jsonpath=available={.status.availableReplicas} "
                  "ready={.status.readyReplicas}", timeout=120, record=False)
        gout_clean = (gout or "").strip()
        m_avail = re.search(r"available=(\d*)", gout_clean)
        m_ready = re.search(r"ready=(\d*)", gout_clean)
        avail_raw = m_avail.group(1) if m_avail else None
        ready_raw = m_ready.group(1) if m_ready else None
        # jsonpath renders a nil count as empty (available= ready=):
        # empty and explicit 0 both mean zero available/ready
        # replicas. Fail closed unless kubectl succeeded and both
        # counts are present and zero.
        zero_replicas = (_r == 0 and m_avail is not None
                         and m_ready is not None
                         and avail_raw in ("", "0")
                         and ready_raw in ("", "0"))
        not_ready = zero_replicas
        tunnel_reached = self.tunnel_up(timeout_s=20)
        self.tunnel_down()
        self.phases["incompatible_upgrade_attempt"] = {
            "helmRc": rc, "helmOutTail": tail(out, 400),
            "helmErrTail": tail(err, 400),
            "deploymentImage": image,
            "guardInLogs": guard, "podLogTail": tail(logs, 600),
            "deploymentStatus": gout.strip(),
            "availableReplicasRaw": avail_raw,
            "readyReplicasRaw": ready_raw,
            "zeroReplicas": zero_replicas,
            "deploymentStatusRc": _r,
            "tunnelReachedReadyz": tunnel_reached,
            "helmHistory": self.helm_history_text(),
        }
        ok = (helm_failed and guard and not_ready and not tunnel_reached
              and image == self.image_ref("bad"))
        return self.check(
            "controlled_failure_incompatible_upgrade", "AC2", ok,
            f"helm upgrade --wait --timeout=150s to laboratory bad build rc={rc} "
            f"(must fail); out={tail(out, 300)} err={tail(err, 300)}; "
            f"deployment image={image} expected-bad={self.image_ref('bad')} "
            f"match={image == self.image_ref('bad')}; "
            f"guard-in-pod-logs={guard} log-tail={tail(logs, 300)!r}; "
            f"deployment {gout.strip()} not-ready={not_ready} "
            f"zero-replicas={zero_replicas} "
            f"availableRaw={avail_raw!r} readyRaw={ready_raw!r}; "
            f"tunnel reached /readyz={tunnel_reached} (must be False); "
            f"diag={tail(self.tunnel_diag(), 200)}")

    def inspect_original_after_failure(self):
        inspected, insp_err = self.run_inspect(
            ORIG_CLAIM, "hdb301-inspect-postfailure")
        if inspected is None:
            return self.check("original_pvc_intact_after_failure", "AC2",
                              False, f"inspect failed: {insp_err}")
        files, task_ok, evidence_ok, journal_ok = self._inspect_compare(inspected)
        pre_files = {}
        if self.inspect_pre:
            pre_files = {f["path"]: f["sha256"]
                         for f in self.inspect_pre.get("files") or []}
        files_stable = all(files.get(k) == v for k, v in pre_files.items()
                           if k in (self.task1_rel, self.evidence_rel))
        self.phases["inspect_postfailure"] = {
            "files": len(files),
            "task1Sha256": files.get(self.task1_rel),
            "evidenceSha256": files.get(self.evidence_rel),
        }
        return self.check(
            "original_pvc_intact_after_failure", "AC2",
            task_ok and evidence_ok and journal_ok and files_stable,
            f"inspect {ORIG_CLAIM} after failed upgrade: task1-match={task_ok} "
            f"evidence-match={evidence_ok} journal-match={journal_ok} "
            f"task/evidence-stable-vs-pre={files_stable} files={len(files)} "
            f"err={insp_err!r}")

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
        code = self.wait_job_done(job_name, pod) if (stream_rc == 0 and touch_ok) else None
        _rc, logs, _e = self.kubectl("logs", f"pod/{pod}", "-n", APP_NS,
                                     timeout=120, record=False)
        self.delete_job(job_name)
        return code, (f"pod={pod} stream-rc={stream_rc}({stream_err}) "
                      f"touch={touch_ok}({touch_err}) exit={code} "
                      f"logs={tail(logs, 400)}")

    def restore_to_new_pvc(self):
        ok_pvc, pvc_detail = self.make_pvc(RESTORED_CLAIM)
        if not ok_pvc:
            return self.check("restore_job_complete", "AC2", False,
                              f"restored PVC: {pvc_detail}")
        try:
            plain = self.decrypt_backup(self.enc_bytes)
            host_ok = sha256_bytes(plain) == self.tar_sha
        except Exception as exc:
            return self.check("restore_job_complete", "AC2", False,
                              f"host decrypt failed: {exc!r}")
        code, detail = self._run_restore_job(
            "hdb301-restore", RESTORED_CLAIM, plain, self.tar_sha)
        restored_ok = code == 0 and "RESTORE_OK" in detail and host_ok
        if not self.check(
                "restore_job_complete", "AC2", restored_ok,
                f"new PVC {RESTORED_CLAIM} ({pvc_detail}); host decrypt "
                f"sha-match={host_ok}; job exit={code}; {detail}"):
            return False
        inspected, insp_err = self.run_inspect(
            RESTORED_CLAIM, "hdb301-inspect-restored")
        if inspected is None:
            return self.check("restored_files_and_journal_match", "AC2",
                              False, f"inspect failed: {insp_err}")
        files, task_ok, evidence_ok, journal_ok = self._inspect_compare(inspected)
        no_sidecars = not any(p.endswith(("-wal", "-shm")) for p in files)
        no_mutex = not any(p.endswith(".mutex") or ".mutex/" in p for p in files)
        self.phases["inspect_restored"] = {
            "files": len(files),
            "task1Sha256": files.get(self.task1_rel),
            "evidenceSha256": files.get(self.evidence_rel),
        }
        return self.check(
            "restored_files_and_journal_match", "AC2",
            task_ok and evidence_ok and journal_ok and no_sidecars and no_mutex,
            f"inspect {RESTORED_CLAIM} files={len(files)} task1-match={task_ok} "
            f"evidence-match={evidence_ok} journal-match={journal_ok} "
            f"sidecars-absent={no_sidecars} mutex-absent={no_mutex} "
            f"err={insp_err!r}")

    def deploy_restored_and_reconcile(self):
        rc, out, err = self.helm(
            *self.chart_argv("upgrade", "n", False,
                             existing_claim=RESTORED_CLAIM,
                             extra_sets=["resources.limits.memory=768Mi"]),
            timeout=600)
        if rc != 0:
            return self.check(
                "service_reconciles_on_new_pvc_before_writes", "AC2", False,
                f"helm upgrade rc={rc} out={tail(out)} err={tail(err)}")
        ready, rdetail = self.rollout_ready()
        claim, replicas = self.deployment_claim()
        image = self.deployment_image()
        if not ready or claim != RESTORED_CLAIM:
            return self.check(
                "service_reconciles_on_new_pvc_before_writes", "AC2", False,
                f"rollout {rdetail}; deployment claim={claim} "
                f"replicas={replicas} image={image}")
        ok, detail = self.verify_content("restored_on_new_pvc")
        orig_info = self.pvc_info(ORIG_CLAIM) or {}
        self.phases["restored_deployment"] = {
            "deploymentImage": image, "claim": claim,
            "origPvcUid": orig_info.get("uid"),
            "helmHistory": self.helm_history_text(),
        }
        return self.check(
            "service_reconciles_on_new_pvc_before_writes", "AC2",
            ok and image == self.image_ref("n"),
            f"helm upgrade existingClaim={RESTORED_CLAIM} image=N rc={rc}; "
            f"rollout {rdetail}; claim={claim} image={image}; {detail}")

    def write_after_verify(self):
        if not self.tunnel_up():
            return self.check("write_accepted_after_verify", "AC2", False,
                              "port-forward down; " + self.tunnel_diag())
        details = []
        ok = True
        new_id = None
        try:
            status, body = self.http_tunnel("POST", "/api/tasks", {
                "title": TASK3_TITLE,
                "description": "Creada tras la restauracion verificada (HDB-301)",
            })
            new_id = find_task_id(json.loads(body)) if status in (200, 201) else None
            ok = ok and status in (200, 201) and bool(new_id)
            details.append(f"POST /api/tasks={status} id={new_id}")
            if new_id:
                status, body = self.http_tunnel("GET", f"/api/tasks/{new_id}")
                ok = ok and status == 200 and TASK3_TITLE in body
                details.append(
                    f"GET new task={status} title-present={TASK3_TITLE in body}")
        except (OSError, http.client.HTTPException, json.JSONDecodeError) as exc:
            ok = False
            details.append(f"exception={exc!r}")
        finally:
            self.tunnel_down()
        self.host["postRestoreWrite"] = {"id": new_id, "accepted": ok}
        return self.check("write_accepted_after_verify", "AC2", ok,
                          "; ".join(details))

    # -- uninstall must not destroy data ----------------------------------

    def uninstall_preserves(self):
        rc, out, err = self.helm(
            "uninstall", RELEASE, "-n", APP_NS, timeout=600)
        if rc != 0:
            return self.check("uninstall_keeps_pvc", "AC2", False,
                              f"helm uninstall rc={rc} out={tail(out)} err={tail(err)}")
        # Deployment/Service gone; chart-created PVC kept by policy.
        gone_deadline = time.time() + 180
        dep_gone = False
        while time.time() < gone_deadline and not dep_gone:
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
        pvc_ok = (
            dep_gone and info is not None
            and info.get("uid") == self.pvc_uid_orig
            and info.get("volume") == self.pvc_volume_orig
            and keep == "keep"
            and restored_info is not None
        )
        self.phases["after_uninstall"] = {
            "helmRc": rc, "deploymentGone": dep_gone,
            "origPvc": info, "restoredPvcExists": restored_info is not None,
        }
        if not self.check(
                "uninstall_keeps_pvc", "AC2", pvc_ok,
                f"helm uninstall rc={rc} out={tail(out)}; deployment gone="
                f"{dep_gone}; chart PVC {ORIG_CLAIM} exists={info is not None} "
                f"uid={((info or {}).get('uid'))} "
                f"(install uid={self.pvc_uid_orig}) "
                f"volume={((info or {}).get('volume'))} "
                f"(install volume={self.pvc_volume_orig}) "
                f"phase={((info or {}).get('phase'))} "
                f"helm.sh/resource-policy={keep!r}; "
                f"manually-created restored PVC exists="
                f"{restored_info is not None}"):
            return False
        inspected, insp_err = self.run_inspect(
            ORIG_CLAIM, "hdb301-inspect-after-uninstall")
        if inspected is None:
            return self.check("uninstall_preserves_data", "AC2", False,
                              f"inspect after uninstall failed: {insp_err}")
        files, task_ok, evidence_ok, journal_ok = self._inspect_compare(inspected)
        return self.check(
            "uninstall_preserves_data", "AC2",
            task_ok and evidence_ok and journal_ok,
            f"inspect {ORIG_CLAIM} AFTER helm uninstall: task1-match={task_ok} "
            f"evidence-match={evidence_ok} journal-match={journal_ok} "
            f"files={len(files)} err={insp_err!r}; data survived uninstall")

    # -- cleanup and receipt ----------------------------------------------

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
            f"podman rm -f rc={reg_rc}; ps-filter still lists it: "
            f"{not registry_gone}")
        self.registry_started = False

        img_detail = []
        local_tags = [b.get("localTag") for b in self.builds.values()]
        for ref in [t for t in local_tags if t] + list(self.push_refs):
            rc, _o, err = self.run(["podman", "rmi", "-f", ref], timeout=300)
            img_detail.append(f"rmi {ref} rc={rc}")
        rc, out, _e = self.run([
            "podman", "images", "--format", "{{.Repository}}:{{.Tag}}",
        ], timeout=120)
        leftover = [line for line in (out or "").splitlines()
                    if "hdb301" in line]
        self.check("cleanup_local_images", "AC1", not leftover,
                   "; ".join(img_detail) + f"; leftover-hdb301-tags={leftover}")

        rc, out, _e = self.run([
            "podman", "ps", "-a", "--format", "{{.Names}}",
            "--filter", "name=hdb301",
        ], timeout=120)
        ours_gone = "hdb301" not in (out or "")
        rc_net, out_net, _e = self.run(["podman", "network", "inspect", "kind"],
                                       timeout=120)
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
                ours_attached = [n for n in names if "hdb301" in n]
            except (json.JSONDecodeError, TypeError, IndexError):
                pass
        self.check(
            "cleanup_kind_network", "AC1", ours_gone and ours_attached == [],
            f"podman ps name=hdb301 empty={ours_gone}; kind network inspect "
            f"rc={rc_net}; attached containers total={total} ours={ours_attached} "
            f"(shared provider network intentionally left in place; "
            f"other workers' containers are not ours to remove)")

    def finish(self):
        checks = self.checks
        passed = sum(1 for c in checks if c["status"] == "PASS")
        ac1 = all(c["status"] == "PASS" for c in checks if c["ac"] == "AC1")
        ac2 = all(c["status"] == "PASS" for c in checks if c["ac"] == "AC2")
        builds_out = []
        for label in ("nminus1", "n", "bad"):
            entry = dict(self.builds.get(label) or {})
            builds_out.append(entry)
        receipt = {
            "task": "HDB-301",
            "builtAt": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "sourceSha": self.source_sha,
            "binarySha256": self.host.get("binarySha256"),
            "buildReceiptSha256": self.host.get("buildReceiptSha256"),
            "builds": builds_out,
            "maintenanceImage": {
                "repository": f"{REGISTRY_ALIAS}:5000/{MAINT_REPO}",
                "manifestDigest": self.maint_digest,
                "base": MAINT_BASE_IMAGE,
            },
            "image": {
                "repository": f"{REGISTRY_ALIAS}:5000/{REGISTRY_REPO}",
                "nminus1Digest": (self.builds.get("nminus1") or {}).get("manifestDigest"),
                "nDigest": (self.builds.get("n") or {}).get("manifestDigest"),
                "badDigest": (self.builds.get("bad") or {}).get("manifestDigest"),
                "pullSource": "local registry:2 sibling on the kind network "
                              "(host loopback publish for podman push); "
                              "node pulled by digest via containerd mirror "
                              "http://registry:5000 (see kind-config.yaml)",
                "buildIdentity": "N-1 and N are separate serial podman "
                                 "builds from the same build-once binary; "
                                 "they differ only in appended lab301 "
                                 "LABEL/ENV tail layers (lab schema 1, "
                                 "compatible) and therefore by manifest "
                                 "digest. The bad build additionally "
                                 "carries the declared laboratory "
                                 "migration-guard wrapper + marker "
                                 "(lab schema 2, incompatible).",
            },
            "schema": {
                "codeProbe": self.host.get("schemaCodeProbe"),
                "dbFingerprintPreFailure": self.host.get(
                    "dbSchemaFingerprintPreFailure"),
                "labBadMechanism": (
                    "Fabricated laboratory incompatibility: the bad "
                    "image's /usr/local/bin/hodei-boards is a shell "
                    "wrapper that refuses to start (exit 1, "
                    "LAB301_SCHEMA_GUARD) when the baked "
                    "/usr/local/share/hodei-boards/lab-schema.txt "
                    "declares status=incompatible, without touching "
                    "the volume; otherwise it execs the real binary "
                    "(hodei-boards.real, same sha256). The product "
                    "itself has no SQLite schema-version marker to "
                    "trigger (see codeProbe), so this simulator is "
                    "the declared stand-in for a future build's "
                    "migration guard."),
            },
            "platform": {
                "provider": "podman (KIND_EXPERIMENTAL_PROVIDER=podman)",
                "cluster": CLUSTER,
                "cni": "kindnetd (kind default, disableDefaultCNI=false)",
                "storage": "kind bundled local-path provisioner "
                           "(rancher.io/local-path, StorageClass standard); "
                           "PVCs ReadWriteOncePod 1Gi; chart-created claim "
                           "carries helm.sh/resource-policy=keep",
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
                "Real two-revision binary upgrade (different Rust "
                "builds): NOT_RUN; N-1/N are declared laboratory "
                "builds from the same binary differing by OCI "
                "labels/env tail layers, as the task allows for the "
                "first version. A product migration spanning "
                "different binaries is therefore NOT_RUN.",
                "Product migration guard against a newer SQLite "
                "schema: NOT_RUN because the product has no such "
                "marker/guard for the local store; the incompatible "
                "upgrade is a declared laboratory wrapper simulator.",
                "Postgres-store schema upgrade/downgrade "
                "(CURRENT_SCHEMA_VERSION=2): NOT_RUN; private "
                "profile uses the local SQLite store.",
                "Encryption inside the maintenance Job: NOT_RUN "
                "(same boundary as HDB-299; host-side AES-256-GCM).",
                "CSI-driver RWOP single-writer enforcement, Cilium "
                "or other CNI, team profile, multi-node cluster, "
                "external registry, docker provider: NOT_RUN.",
            ],
        }
        (self.evidence / "receipt.json").write_text(
            json.dumps(receipt, indent=2, sort_keys=True) + "\n")
        print(f"HDB301 exercise: {passed}/{len(checks)} PASS "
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
            ok = runner.schema_code_probe()
        if ok:
            ok = runner.build_images()
        if ok:
            ok = runner.create_cluster()
        if ok:
            ok = runner.start_registry()
        if ok:
            ok = runner.push_images()
        if ok:
            ok = runner.install_nminus1()
        if ok:
            ok = runner.seed_and_snapshot()
        if ok:
            ok = runner.upgrade_to_n("upgrade_nminus1_to_n_same_pvc")
        if ok:
            vok, vdetail = runner.verify_content("after_upgrade_n")
            ok = runner.check("content_after_upgrade_n", "AC1", vok, vdetail)
        if ok:
            ok = runner.rollback_to_nminus1()
        if ok:
            vok, vdetail = runner.verify_content("after_rollback_nminus1")
            ok = runner.check(
                "content_after_rollback_matches_snapshot", "AC1", vok, vdetail)
        if ok:
            ok = runner.upgrade_to_n("upgrade_back_to_n")
        if ok:
            ok = runner.scale_to_zero("writer_stopped_before_backup")
        if ok:
            ok = runner.backup_phase()
        if ok:
            ok = runner.host_verify_and_encrypt()
        if ok:
            ok = runner.inspect_original_before_failure()
        if ok:
            ok = runner.attempt_incompatible_upgrade()
        if ok:
            # The failed upgrade is the expected outcome above; the
            # exercise continues only if that check passed.
            ok = runner.scale_to_zero("writer_stopped_after_failure")
        if ok:
            ok = runner.inspect_original_after_failure()
        if ok:
            ok = runner.restore_to_new_pvc()
        if ok:
            ok = runner.deploy_restored_and_reconcile()
        if ok:
            ok = runner.write_after_verify()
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










