#!/usr/bin/env python3
"""Validate the private Helm chart locally, without a cluster.

Coverage (no secret, no cluster contact):

- ``helm lint --strict`` and ``helm template`` for the three supported
  configurations: fresh install (``bootstrap=true``), recovery or
  upgrade (chart-managed claim, bootstrap off) and restored volume
  (``persistence.existingClaim`` set, bootstrap off).
- Strict Kubernetes schema validation of every rendered object for
  Kubernetes 1.32.0, 1.34.0 and 1.36.0, through the
  ``kubernetes-validate`` Python package when importable, otherwise
  through ``kubeconform -strict``.
- Confirmation on the render itself: ``Recreate`` strategy, the PVC
  retention annotation (``helm.sh/resource-policy: keep``), the
  digest-pinned image reference and service-account token automount
  disabled, plus a ``sh -n`` syntax check of the startup script.
- Rejection of the nine invalid variants of the rehearsal, hosted
  serving, a second replica and public exposure included.

The repository and digest below are rehearsal placeholders only; a
real install must supply the verified digest of the built image.

Usage: python3 deploy/helm/validate_chart.py

Exit 0: every executed check passed. Exit 1: a check failed.
Exit 2: a required tool is unavailable (reported BLOCKED, never PASS).
"""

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

    print(f"RESULT passed={report.passed} failed={len(report.failed)} "
          f"blocked={len(report.blocked)}")
    if report.failed:
        return 1
    if report.blocked:
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
