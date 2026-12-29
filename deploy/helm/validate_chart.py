#!/usr/bin/env python3
"""Validate the Helm chart locally, without a cluster.

Coverage (no secret, no cluster contact):

- ``helm lint --strict`` and ``helm template`` for the three private
  configurations (HDB-280): fresh install (``bootstrap=true``),
  recovery or upgrade (chart-managed claim, bootstrap off) and
  restored volume (``persistence.existingClaim`` set, bootstrap off).
- The team profile (HDB-293, ``-f values-team.yaml``): base render,
  existing-claim render and the opt-in Gateway API entry. On the
  render: one replica, the unified image entrypoint kept (no
  command override) with ``serve-team`` arguments pointing at the
  referenced existing Secret, ``HODEI_BOARDS_HOSTED_MODE=1``, HTTPS
  probes, ClusterIP exposing only the TLS listener, no Ingress and
  no rendered Secret. Core objects get strict schema validation;
  Gateway API CRDs (not in the core schemas) get structural checks
  and are labelled as such, never as schema PASS.
- Strict Kubernetes schema validation of every core rendered object
  for Kubernetes 1.32.0, 1.34.0 and 1.36.0, through the
  ``kubernetes-validate`` Python package when importable, otherwise
  through ``kubeconform -strict``.
- Confirmation on the render itself: ``Recreate`` strategy, the PVC
  retention annotation (``helm.sh/resource-policy: keep``), the
  digest-pinned image reference and service-account token automount
  disabled, plus a ``sh -n`` syntax check of the private startup
  script.
- Rejection of the invalid variants of both profiles: hosted
  serving under private, a second replica, public exposure, the
  local browser surface under team, a missing operator Secret,
  Gateway API outside the team profile or without class/hostname,
  declared-but-unwired PostgreSQL, open egress and embedded
  sensitive values (unknown credential keys, PEM-shaped revisions
  and PEM markers are also scanned for in versioned values and in
  every render).

The repository and digest below are rehearsal placeholders only; a
real install must supply the verified digest of the built image.
Nothing here contacts a cluster: a live install stays NOT_RUN
until an operator runs it against a real cluster.

Usage: python3 deploy/helm/validate_chart.py

Exit 0: every executed check passed. Exit 1: a check failed.
Exit 2: a required tool is unavailable (reported BLOCKED, never PASS).
"""

import json
import platform
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
CHART = REPO_ROOT / "deploy" / "helm" / "hodei-boards"
TEST_REPOSITORY = "registry.example.invalid/acme/boards"
TEST_DIGEST = "sha256:" + "1" * 64
EXPECTED_IMAGE = f"{TEST_REPOSITORY}@{TEST_DIGEST}"
KUBERNETES_VERSIONS = ("1.32.0", "1.34.0", "1.36.0")
BASE_SETS = [
    "--set", f"image.repository={TEST_REPOSITORY}",
    "--set-string", f"image.digest={TEST_DIGEST}",
]
VALID_CASES = [
    ("alta", ["--set", "bootstrap=true"]),
    ("recuperacion", []),
    ("pvc-existente", ["--set", "persistence.existingClaim=datos"]),
]
REJECTED_VARIANTS = [
    "replicaCount=2",
    "capabilities.hostedHttpServer=true",
    "service.type=LoadBalancer",
    "networkPolicy.enabled=false",
    "persistence.enabled=false",
    "image.tag=latest",
    "authz.existingSecret=auth",
    "securityContext.runAsUser=0",
]
# Team profile (HDB-293). The Secret name is only a rehearsal
# reference: the validator never creates or reads a Secret.
TEAM_SECRET_NAME = "equipo-operador"
TEAM_PUBLIC_HOST = "tablero.example.invalid"
TEAM_BASE_SETS = [
    *BASE_SETS,
    "-f", str(CHART / "values-team.yaml"),
    "--set", f"team.existingSecret={TEAM_SECRET_NAME}",
    "--set", "team.account=acme",
    "--set", "team.source=principal",
    "--set", "team.projectId=tablero",
    "--set", f"team.publicHost={TEAM_PUBLIC_HOST}",
]
TEAM_VALID_CASES = [
    ("equipo", []),
    ("equipo-pvc-existente",
     ["--set", "persistence.existingClaim=datos-equipo"]),
    ("equipo-gateway",
     ["--set", "gateway.enabled=true",
      "--set", "gateway.className=example-passthrough",
      "--set", f"gateway.hostname={TEAM_PUBLIC_HOST}"]),
]
TEAM_SECRET_DIR = "/run/secrets/hodei-boards"
# PEM markers and credential-carrying keys must never appear in
# versioned values or in any render. References by name
# (existingSecret) and the automount token flag are not matches:
# the key patterns anchor at the mapping key.
SENSITIVE_PATTERNS = [
    re.compile(r"-----BEGIN [A-Z ]*(PRIVATE KEY|CERTIFICATE)-----"),
    re.compile(r"(?im)^\s*(password|passwd|private[-_]?key)\s*:"),
    re.compile(r"(?im)^\s*token\s*:\s*\S"),
]
GATEWAY_API_PREFIX = "gateway.networking.k8s.io/"


class Report:
    def __init__(self):
        self.passed = 0
        self.failed = []
        self.blocked = []

    def ok(self, label):
        self.passed += 1
        print(f"PASS {label}")

    def fail(self, label, detail=""):
        self.failed.append(label)
        suffix = f" :: {detail}" if detail else ""
        print(f"FAIL {label}{suffix}")

    def block(self, label, detail=""):
        self.blocked.append(label)
        suffix = f" :: {detail}" if detail else ""
        print(f"BLOCKED {label}{suffix}")

    def check(self, condition, label, detail=""):
        if condition:
            self.ok(label)
        else:
            self.fail(label, detail)


def run_helm(args, timeout=120):
    return subprocess.run(
        ["helm", *args], capture_output=True, text=True, timeout=timeout)


def first_line(text):
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    return lines[0][:240] if lines else ""


def tool_versions():
    versions = [f"python {platform.python_version()}"]
    if shutil.which("helm") is None:
        versions.append("helm absent")
    else:
        helm = run_helm(["version", "--short"], timeout=30)
        versions.append(f"helm {(helm.stdout or helm.stderr).strip()}")
    kubeconform = shutil.which("kubeconform")
    if kubeconform:
        out = subprocess.run([kubeconform, "-v"], capture_output=True,
                             text=True, timeout=30)
        versions.append(f"kubeconform {(out.stdout or out.stderr).strip()}")
    else:
        versions.append("kubeconform absent")
    try:
        import kubernetes_validate
        versions.append(
            f"kubernetes-validate {kubernetes_validate.__version__}")
    except ImportError:
        versions.append("kubernetes-validate absent")
    return ", ".join(versions)


def strict_validate(report, label, rendered, objects):
    """Strict-schema validation through the best available tool."""
    try:
        import kubernetes_validate
    except ImportError:
        kubernetes_validate = None
    if kubernetes_validate is not None:
        for version in KUBERNETES_VERSIONS:
            try:
                for obj in objects:
                    kubernetes_validate.validate(obj, version, strict=True)
                report.ok(f"strict[{label}] kubernetes-validate {version}")
            except Exception as error:  # noqa: BLE001 - reported as FAIL
                report.fail(f"strict[{label}] kubernetes-validate {version}",
                            first_line(str(error)))
        return
    kubeconform = shutil.which("kubeconform")
    if kubeconform is None:
        report.block(
            f"strict[{label}]",
            "neither kubernetes-validate nor kubeconform is available; "
            "install one of them and rerun this script")
        return
    with tempfile.NamedTemporaryFile(
            "w", suffix=".yaml", delete=False) as handle:
        handle.write(rendered)
        path = handle.name
    try:
        for version in KUBERNETES_VERSIONS:
            out = subprocess.run(
                [kubeconform, "-strict", "-summary",
                 "-kubernetes-version", version, path],
                capture_output=True, text=True, timeout=180)
            valid = (out.returncode == 0
                     and re.search(r"Invalid: 0", out.stdout or "") is not None)
            report.check(
                valid, f"strict[{label}] kubeconform {version}",
                first_line(out.stderr or out.stdout))
    finally:
        Path(path).unlink(missing_ok=True)


def check_render(report, label, case_sets, objects):
    by_kind = {}
    for obj in objects:
        by_kind.setdefault(obj["kind"], []).append(obj)
    deployment = by_kind.get("Deployment", [{}])[0]
    pod_spec = (deployment.get("spec", {}).get("template", {})
                .get("spec", {}))
    containers = pod_spec.get("containers", [])
    container = containers[0] if containers else {}
    script = ""
    if container.get("args"):
        script = container["args"][0]

    report.check(
        deployment.get("spec", {}).get("strategy", {}).get("type")
        == "Recreate",
        f"render[{label}] strategy Recreate")
    report.check(container.get("image") == EXPECTED_IMAGE,
                 f"render[{label}] digest-pinned image",
                 f"image={container.get('image')!r}")
    report.check(pod_spec.get("automountServiceAccountToken") is False,
                 f"render[{label}] pod token automount disabled")
    sa_disabled = all(
        sa.get("automountServiceAccountToken") is False
        for sa in by_kind.get("ServiceAccount", []))
    report.check(sa_disabled,
                 f"render[{label}] serviceaccount token automount disabled")
    report.check("startupProbe" in container,
                 f"render[{label}] startup probe present")
    report.check("Secret" not in by_kind,
                 f"render[{label}] no Secret rendered")

    claims = pod_spec.get("volumes", [])
    data_volume = next((v for v in claims if v.get("name") == "data"), {})
    claim_name = data_volume.get("persistentVolumeClaim", {}).get("claimName")

    if label == "pvc-existente":
        report.check("PersistentVolumeClaim" not in by_kind,
                     f"render[{label}] no claim rendered")
        report.check(claim_name == "datos",
                     f"render[{label}] existing claim referenced",
                     f"claimName={claim_name!r}")
    else:
        report.check("PersistentVolumeClaim" in by_kind,
                     f"render[{label}] claim rendered")
        pvc = by_kind.get("PersistentVolumeClaim", [{}])[0]
        keep = (pvc.get("metadata", {}).get("annotations", {})
                .get("helm.sh/resource-policy"))
        report.check(keep == "keep",
                     f"render[{label}] claim retention keep",
                     f"annotation={keep!r}")

    if label == "alta":
        report.check("hodei-boards init" in script,
                     f"render[{label}] startup initializes fresh volume")
    else:
        report.check("Missing project. Bootstrap or restore" in script,
                     f"render[{label}] startup refuses missing project")
        report.check("hodei-boards init" not in script,
                     f"render[{label}] startup does not initialize")

    syntax = subprocess.run(["sh", "-n"], input=script, text=True,
                            capture_output=True, timeout=30)
    report.check(syntax.returncode == 0,
                 f"render[{label}] startup script sh -n",
                 first_line(syntax.stderr))


def scan_sensitive(report, label, text):
    """Fail if PEM material or a credential literal appears."""
    for index, pattern in enumerate(SENSITIVE_PATTERNS):
        match = pattern.search(text)
        report.check(match is None,
                     f"sensitive[{label}] patron-{index} sin material embebido",
                     f"pattern={pattern.pattern!r} match={match.group(0)[:80]!r}" if match else "")


def check_team_render(report, label, objects, rendered):
    by_kind = {}
    for obj in objects:
        by_kind.setdefault(obj["kind"], []).append(obj)
    deployment = by_kind.get("Deployment", [{}])[0]
    pod_spec = (deployment.get("spec", {}).get("template", {})
                .get("spec", {}))
    containers = pod_spec.get("containers", [])
    container = containers[0] if containers else {}
    args = [str(arg) for arg in container.get("args", [])]
    joined = " ".join(args)
    env = {entry.get("name"): entry.get("value")
           for entry in container.get("env", [])}

    report.check(deployment.get("spec", {}).get("replicas") == 1,
                 f"render[{label}] replicas 1")
    report.check(
        deployment.get("spec", {}).get("strategy", {}).get("type")
        == "Recreate",
        f"render[{label}] strategy Recreate")
    report.check(container.get("image") == EXPECTED_IMAGE,
                 f"render[{label}] digest-pinned image",
                 f"image={container.get('image')!r}")
    report.check(pod_spec.get("automountServiceAccountToken") is False,
                 f"render[{label}] pod token automount disabled")
    report.check("Secret" not in by_kind,
                 f"render[{label}] no Secret rendered")
    report.check("Ingress" not in by_kind,
                 f"render[{label}] no Ingress rendered")

    # The unified image entrypoint stays in charge: no command
    # override, serve-team as the first argument, hosted mode on
    # (the binary then refuses the local browser command itself).
    report.check("command" not in container,
                 f"render[{label}] image entrypoint kept (no command)")
    report.check(bool(args) and args[0] == "serve-team",
                 f"render[{label}] serve-team is the process",
                 f"args[0]={args[0] if args else None!r}")
    for flag, suffix in (("--identities", "identities"),
                         ("--tls-cert", "tls.crt"),
                         ("--tls-key", "tls.key"),
                         ("--policy", "policy.cedar")):
        report.check(f"{TEAM_SECRET_DIR}/{suffix}" in joined
                     and flag in args,
                     f"render[{label}] {flag} from referenced Secret")
    report.check("browser" not in args and "--host" in args,
                 f"render[{label}] no local browser command")
    report.check(env.get("HODEI_BOARDS_HOSTED_MODE") == "1",
                 f"render[{label}] hosted mode requested")
    report.check("HODEI_BOARDS_BOOTSTRAP" not in env,
                 f"render[{label}] no bootstrap init")

    ports = {port.get("name"): port.get("containerPort")
             for port in container.get("ports", [])}
    report.check(ports.get("https") == 6420 and ports.get("admin") == 6421,
                 f"render[{label}] https+admin container ports",
                 f"ports={ports!r}")

    volumes = {vol.get("name"): vol for vol in pod_spec.get("volumes", [])}
    secret_vol = volumes.get("team-secret", {}).get("secret", {})
    report.check(secret_vol.get("secretName") == TEAM_SECRET_NAME,
                 f"render[{label}] existing Secret referenced",
                 f"secretName={secret_vol.get('secretName')!r}")
    report.check(secret_vol.get("optional") is False,
                 f"render[{label}] Secret mount required (not optional)")
    mounts = {mount.get("name"): mount
              for mount in container.get("volumeMounts", [])}
    report.check(mounts.get("team-secret", {}).get("readOnly") is True,
                 f"render[{label}] Secret mount read-only")

    for probe_name in ("startupProbe", "readinessProbe", "livenessProbe"):
        http_get = container.get(probe_name, {}).get("httpGet", {})
        report.check(http_get.get("scheme") == "HTTPS"
                     and http_get.get("port") == "https",
                     f"render[{label}] {probe_name} over HTTPS")

    services = by_kind.get("Service", [{}])
    service = services[0] if services else {}
    svc_ports = service.get("spec", {}).get("ports", [])
    report.check(service.get("spec", {}).get("type") == "ClusterIP"
                 and len(svc_ports) == 1
                 and svc_ports[0].get("name") == "https"
                 and svc_ports[0].get("port") == 6420,
                 f"render[{label}] ClusterIP exposes only TLS listener",
                 f"ports={svc_ports!r}")

    configmaps = by_kind.get("ConfigMap", [{}])
    configmap = configmaps[0] if configmaps else {}
    data = configmap.get("data", {})
    report.check(data.get("servingProfile") == "team",
                 f"render[{label}] servingProfile team")
    try:
        caps = json.loads(data.get("capabilities.json", "{}"))
    except Exception:  # noqa: BLE001 - reported as FAIL below
        caps = {}
    report.check(caps.get("hostedHttpServer") is True
                 and caps.get("hostedPostgresServer") is False
                 and caps.get("browserApi") is True,
                 f"render[{label}] team capabilities declared",
                 f"capabilities={caps!r}")

    policies = by_kind.get("NetworkPolicy", [{}])
    policy = policies[0] if policies else {}
    policy_spec = policy.get("spec", {})
    report.check(bool(policy_spec.get("podSelector")),
                 f"render[{label}] network policy present")
    report.check(not policy_spec.get("egress"),
                 f"render[{label}] egress closed (PG declared, not wired)")

    gateways = by_kind.get("Gateway", [])
    tls_routes = by_kind.get("TLSRoute", [])
    if label == "equipo-gateway":
        report.check(len(gateways) == 1 and len(tls_routes) == 1,
                     f"render[{label}] Gateway+TLSRoute rendered")
        gw_spec = gateways[0].get("spec", {}) if gateways else {}
        listeners = gw_spec.get("listeners", [])
        listener = listeners[0] if listeners else {}
        report.check(listener.get("protocol") == "TLS"
                     and listener.get("port") == 443
                     and listener.get("tls", {}).get("mode") == "Passthrough",
                     f"render[{label}] Gateway TLS passthrough")
        route_spec = tls_routes[0].get("spec", {}) if tls_routes else {}
        backends = (route_spec.get("rules", [{}])[0].get("backendRefs", [])
                    if route_spec.get("rules") else [])
        report.check(route_spec.get("hostnames") == [TEAM_PUBLIC_HOST]
                     and backends
                     and backends[0].get("port") == 6420,
                     f"render[{label}] TLSRoute to TLS listener")
    else:
        report.check(not gateways and not tls_routes,
                     f"render[{label}] no Gateway entry by default")

    scan_sensitive(report, label, rendered)


def main():
    report = Report()
    print(f"versions: {tool_versions()}")
    print(f"chart: {CHART}")
    if shutil.which("helm") is None:
        report.block("helm",
                     "helm not found in PATH; install Helm 3.19+ "
                     "(or newer) and rerun")
        print(f"RESULT BLOCKED passed={report.passed} "
              f"blocked={len(report.blocked)}")
        return 2
    try:
        import yaml
    except ImportError:
        report.block("yaml", "PyYAML is not importable; "
                             "install it and rerun")
        print(f"RESULT BLOCKED passed={report.passed} "
              f"blocked={len(report.blocked)}")
        return 2

    for label, case_sets in VALID_CASES:
        lint = run_helm(["lint", str(CHART), "--strict",
                         *BASE_SETS, *case_sets])
        report.check(lint.returncode == 0, f"lint[{label}] --strict",
                     first_line(lint.stderr or lint.stdout))
        rendered_run = run_helm(
            ["template", "boards", str(CHART), "--namespace", "boards",
             *BASE_SETS, *case_sets])
        report.check(rendered_run.returncode == 0, f"render[{label}]",
                     first_line(rendered_run.stderr))
        if rendered_run.returncode != 0:
            continue
        objects = [doc for doc in yaml.safe_load_all(rendered_run.stdout)
                   if doc]
        check_render(report, label, case_sets, objects)
        strict_validate(report, label, rendered_run.stdout, objects)
        scan_sensitive(report, label, rendered_run.stdout)

    for variant in REJECTED_VARIANTS:
        rejected = run_helm(
            ["template", "boards", str(CHART), "--namespace", "boards",
             *BASE_SETS, "--set", variant])
        report.check(rejected.returncode != 0, f"reject[{variant}]",
                     "helm template unexpectedly succeeded")
    no_digest = run_helm(["template", "boards", str(CHART),
                          "--namespace", "boards"])
    report.check(no_digest.returncode != 0, "reject[sin-digest]",
                 "helm template unexpectedly succeeded without digest")

    # Team profile (HDB-293): valid renders, then fail-closed
    # rejections. Gateway API kinds are not in the core schemas, so
    # the gateway case strict-validates its core subset and relies
    # on the structural checks in check_team_render for the CRDs.
    for label, case_sets in TEAM_VALID_CASES:
        lint = run_helm(["lint", str(CHART), "--strict",
                         *TEAM_BASE_SETS, *case_sets])
        report.check(lint.returncode == 0, f"lint[{label}] --strict",
                     first_line(lint.stderr or lint.stdout))
        rendered_run = run_helm(
            ["template", "boards", str(CHART), "--namespace", "boards",
             *TEAM_BASE_SETS, *case_sets])
        report.check(rendered_run.returncode == 0, f"render[{label}]",
                     first_line(rendered_run.stderr))
        if rendered_run.returncode != 0:
            continue
        objects = [doc for doc in yaml.safe_load_all(rendered_run.stdout)
                   if doc]
        check_team_render(report, label, objects, rendered_run.stdout)
        core_objects = [obj for obj in objects
                        if not str(obj.get("apiVersion", "")).startswith(
                            GATEWAY_API_PREFIX)]
        if len(core_objects) != len(objects):
            core_rendered = yaml.safe_dump_all(core_objects)
            report.ok(f"strict[{label}] Gateway CRDs structural-only "
                      "(core schemas do not cover gateway.networking.k8s.io)")
        else:
            core_rendered = rendered_run.stdout
        strict_validate(report, label, core_rendered, core_objects)

    def team_reject(label, sets, needle):
        run = run_helm(["template", "boards", str(CHART),
                        "--namespace", "boards", *sets])
        detail = first_line(run.stderr or run.stdout)
        report.check(run.returncode != 0 and needle in (run.stderr + run.stdout),
                     f"reject[{label}]",
                     detail if run.returncode == 0 else detail[:240])

    team_fields = [item for item in TEAM_BASE_SETS]
    team_reject("equipo-sin-secreto",
                [*BASE_SETS, "-f", str(CHART / "values-team.yaml"),
                 "--set", "team.account=acme", "--set", "team.source=principal",
                 "--set", "team.projectId=tablero",
                 "--set", f"team.publicHost={TEAM_PUBLIC_HOST}"],
                "team.existingSecret")
    team_reject("equipo-bootstrap", [*team_fields, "--set", "bootstrap=true"],
                "bootstrap")
    team_reject("equipo-perfil-browser",
                [*team_fields, "--set", "profile=browser"], "profile")
    team_reject("equipo-sin-browser-gated",
                [*team_fields, "--set", "capabilities.browserApi=false"],
                "capabilities")
    team_reject("equipo-replicas-2", [*team_fields, "--set", "replicaCount=2"],
                "replica")
    team_reject("equipo-gateway-sin-clase",
                [*team_fields, "--set", "gateway.enabled=true"], "gateway")
    team_reject("privado-gateway",
                [*BASE_SETS, "--set", "gateway.enabled=true",
                 "--set", "gateway.className=example-passthrough",
                 "--set", f"gateway.hostname={TEAM_PUBLIC_HOST}"],
                "Gateway")
    team_reject("equipo-postgres-cableado",
                [*team_fields, "--set", "postgres.enabled=true"], "postgres")
    team_reject("equipo-egress-abierto",
                [*team_fields, "--set-json",
                 'networkPolicy.egress=[{"to":[{"port":5432}]}]'], "egress")
    team_reject("secreto-embebido-clave",
                [*team_fields, "--set", "team.password=canary-293"],
                "password")
    team_reject("secreto-embebido-pem",
                [*team_fields, "--set",
                 "team.policyRevision=-----BEGIN-PRIVATE-KEY-----"],
                "policyRevision")

    # Versioned values must carry references only: every
    # existingSecret entrypoint stays empty in the chart files and
    # no PEM or credential literal is versioned.
    for values_name in ("values.yaml", "values-team.yaml"):
        text = (CHART / values_name).read_text(encoding="utf-8")
        scan_sensitive(report, f"fuente:{values_name}", text)
        leaked = [line.strip() for line in text.splitlines()
                  if "existingSecret:" in line
                  and not line.rstrip().endswith("''")
                  and not line.rstrip().endswith('""')]
        report.check(not leaked,
                     f"sensitive[fuente:{values_name}] existingSecret solo nombre vacio en repo",
                     "; ".join(leaked[:2]))

    print(f"RESULT passed={report.passed} failed={len(report.failed)} "
          f"blocked={len(report.blocked)}")
    if report.failed:
        return 1
    if report.blocked:
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
