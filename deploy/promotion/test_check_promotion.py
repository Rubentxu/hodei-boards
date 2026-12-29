#!/usr/bin/env python3
"""Offline tests for the HDB-304 promotion gate and Flux renderer.

Every deny code of the gate has a synthetic case here; the live
kind exercise (compat/evidence/hdb-304/) replays the cluster-backed
cases against a real snapshot. No cluster or secret is involved.

Usage: python3 deploy/promotion/test_check_promotion.py
Exit 0: all cases pass. Exit 1: a case failed.
"""

import copy
import importlib.util
import json
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
NS = "boards-priv"
REPO_REF = "registry.example.invalid/acme/boards"
IMG_DIGEST = "sha256:" + "1" * 64
OTHER_DIGEST = "sha256:" + "2" * 64
CHART_DIGEST = "sha256:" + "3" * 64
SA_NAME = "boards-hodei-boards"
LABELS = {"app.kubernetes.io/name": "hodei-boards",
          "app.kubernetes.io/instance": "boards"}

spec = importlib.util.spec_from_file_location("check_promotion", HERE / "check_promotion.py")
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)

FAILURES = []
CASE_COUNT = [0]


def good_rendered():
    return [
        {"apiVersion": "v1", "kind": "ServiceAccount",
         "metadata": {"name": SA_NAME, "namespace": NS},
         "automountServiceAccountToken": False},
        {"apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy",
         "metadata": {"name": SA_NAME, "namespace": NS},
         "spec": {"podSelector": {"matchLabels": dict(LABELS)},
                  "policyTypes": ["Ingress", "Egress"],
                  "ingress": [], "egress": []}},
        {"apiVersion": "apps/v1", "kind": "Deployment",
         "metadata": {"name": SA_NAME, "namespace": NS},
         "spec": {"template": {
             "metadata": {"labels": dict(LABELS)},
             "spec": {
                 "serviceAccountName": SA_NAME,
                 "automountServiceAccountToken": False,
                 "securityContext": {"runAsUser": 10001},
                 "containers": [{
                     "name": "hodei-boards",
                     "image": f"{REPO_REF}@{IMG_DIGEST}",
                     "securityContext": {
                         "allowPrivilegeEscalation": False,
                         "runAsUser": 10001,
                         "capabilities": {"drop": ["ALL"]}},
                 }],
                 "volumes": [{"name": "data", "persistentVolumeClaim": {
                     "claimName": f"{SA_NAME}-data"}}],
             }}}},
    ]


def good_snapshot():
    return {
        "namespace": NS, "cni": "kindnetd",
        "networkpolicies": [copy.deepcopy(good_rendered()[1])],
        "roles": [], "clusterroles": [{
            "kind": "ClusterRole", "metadata": {"name": "cluster-admin"},
            "rules": [{"apiGroups": ["*"], "resources": ["*"],
                       "verbs": ["*"]}]}],
        "rolebindings": [], "clusterrolebindings": [],
        "serviceaccounts": [copy.deepcopy(good_rendered()[0])],
        "storageclasses": [{"kind": "StorageClass",
                            "metadata": {"name": "standard"},
                            "provisioner": "rancher.io/local-path"}],
        "csidrivers": [],
        "pvcs": [{"kind": "PersistentVolumeClaim",
                  "metadata": {"name": f"{SA_NAME}-data", "namespace": NS},
                  "spec": {"storageClassName": "standard",
                           "accessModes": ["ReadWriteOncePod"],
                           "volumeName": "pvc-test"},
                  "status": {"phase": "Bound"}}],
        "secrets": [],
    }


def good_evidence():
    return {
        "storageClass": "standard",
        "provisioner": "rancher.io/local-path",
        "provisionerKind": "non-csi-provisioner",
        "pvcs": [{"namespace": NS, "name": f"{SA_NAME}-data",
                  "phase": "Bound"}],
    }


def good_opts():
    return {
        "namespace": NS,
        "expected_image_repository": REPO_REF,
        "expected_image_digest": IMG_DIGEST,
        "expected_chart_digest": CHART_DIGEST,
        "observed_chart_digest": CHART_DIGEST,
        "allowed_secret_names": [], "strict": False,
    }


_USE_GOOD = object()


def evaluate(rendered=_USE_GOOD, snapshot=_USE_GOOD, evidence=_USE_GOOD,
             opts=_USE_GOOD):
    result, _ctx = gate.evaluate(
        good_rendered() if rendered is _USE_GOOD else rendered,
        good_snapshot() if snapshot is _USE_GOOD else snapshot,
        good_evidence() if evidence is _USE_GOOD else evidence,
        good_opts() if opts is _USE_GOOD else opts)
    return result


def verdict_codes(result):
    return {c.get("code") for c in result["checks"] if c.get("code")}


def case(name, condition, detail=""):
    CASE_COUNT[0] += 1
    status = "PASS" if condition else "FAIL"
    print(f"{status} {name} {detail}")
    if not condition:
        FAILURES.append(name)


def expect_deny(name, code, **kwargs):
    result = evaluate(**kwargs)
    case(name, result["verdict"] == "DENY" and code in verdict_codes(result),
         f"verdict={result['verdict']} codes={sorted(verdict_codes(result))}")
    return result


def deployment(rendered):
    return next(d for d in rendered if d["kind"] == "Deployment")


def pod_spec(rendered):
    return deployment(rendered)["spec"]["template"]["spec"]


def app_container(rendered):
    return pod_spec(rendered)["containers"][0]


def main():
    # Positive: local-path provisioner verifies, enforcement and the
    # CSI driver stay NOT_RUN; non-strict promotes, strict denies.
    result = evaluate()
    case("positive-promotes-with-not-run",
         result["verdict"] == "PROMOTE"
         and "networkpolicy-enforcement-not-evidenced" in verdict_codes(result)
         and "csi-driver-not-run" in verdict_codes(result),
         f"codes={sorted(verdict_codes(result))}")
    strict_opts = good_opts(); strict_opts["strict"] = True
    case("strict-denies-on-not-run",
         evaluate(opts=strict_opts)["verdict"] == "DENY")

    # Digest and chart pin.
    rendered = good_rendered()
    app_container(rendered)["image"] = f"{REPO_REF}@{OTHER_DIGEST}"
    expect_deny("digest-mismatch", "digest-mismatch", rendered=rendered)
    rendered = good_rendered()
    app_container(rendered)["image"] = f"{REPO_REF}:latest"
    expect_deny("latest-tag-denied", "image-not-pinned-by-digest",
                rendered=rendered)
    rendered = good_rendered()
    app_container(rendered)["image"] = f"{REPO_REF}:0.1.0@{IMG_DIGEST}"
    expect_deny("tag-plus-digest-denied", "image-not-pinned-by-digest",
                rendered=rendered)
    opts = good_opts(); opts["observed_chart_digest"] = "sha256:" + "9" * 64
    expect_deny("chart-digest-mismatch", "chart-digest-mismatch", opts=opts)
    opts = good_opts(); opts["observed_chart_digest"] = ""
    expect_deny("chart-digest-missing", "chart-digest-missing", opts=opts)

    # Broad credentials: cluster-admin, wildcard role, secret read,
    # token automount, privileged container, secret mount/render.
    snapshot = good_snapshot()
    snapshot["clusterrolebindings"] = [{
        "kind": "ClusterRoleBinding", "metadata": {"name": "neg-admin"},
        "roleRef": {"kind": "ClusterRole", "name": "cluster-admin"},
        "subjects": [{"kind": "ServiceAccount", "name": SA_NAME,
                      "namespace": NS}]}]
    expect_deny("cluster-admin-binding", "broad-credentials-cluster-admin",
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["roles"] = [{
        "kind": "Role", "metadata": {"name": "wide", "namespace": NS},
        "rules": [{"apiGroups": [""], "resources": ["pods"],
                   "verbs": ["*"]}]}]
    snapshot["rolebindings"] = [{
        "kind": "RoleBinding", "metadata": {"name": "wide", "namespace": NS},
        "roleRef": {"kind": "Role", "name": "wide"},
        "subjects": [{"kind": "ServiceAccount", "name": SA_NAME}]}]
    expect_deny("wildcard-role", "broad-credentials-wildcard-rule",
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["roles"] = [{
        "kind": "Role", "metadata": {"name": "reader", "namespace": NS},
        "rules": [{"apiGroups": [""], "resources": ["secrets"],
                   "verbs": ["get", "list"]}]}]
    snapshot["rolebindings"] = [{
        "kind": "RoleBinding", "metadata": {"name": "reader", "namespace": NS},
        "roleRef": {"kind": "Role", "name": "reader"},
        "subjects": [{"kind": "ServiceAccount", "name": SA_NAME}]}]
    expect_deny("secret-read-rule", "broad-credentials-secret-read-rule",
                snapshot=snapshot)
    rendered = good_rendered()
    del pod_spec(rendered)["automountServiceAccountToken"]
    expect_deny("sa-token-automount", "sa-token-automount-not-disabled",
                rendered=rendered)
    rendered = good_rendered()
    app_container(rendered)["securityContext"]["privileged"] = True
    expect_deny("privileged-container", "privileged-container",
                rendered=rendered)
    rendered = good_rendered()
    app_container(rendered)["securityContext"]["runAsUser"] = 0
    expect_deny("run-as-root", "privileged-container", rendered=rendered)
    rendered = good_rendered()
    rendered.append({"apiVersion": "v1", "kind": "Secret",
                     "metadata": {"name": "bad", "namespace": NS},
                     "stringData": {"k": "v"}})
    expect_deny("rendered-secret", "rendered-secret-present",
                rendered=rendered)
    rendered = good_rendered()
    pod_spec(rendered)["volumes"].append(
        {"name": "creds", "secret": {"secretName": "operator-creds"}})
    app_container(rendered)["volumeMounts"] = [
        {"name": "creds", "mountPath": "/run/secrets/x", "readOnly": True}]
    expect_deny("unexpected-secret-mount", "unexpected-secret-mount",
                rendered=rendered)

    # NetworkPolicy: missing, wrong selector, open ingress/egress,
    # incomplete policyTypes (live and rendered).
    snapshot = good_snapshot(); snapshot["networkpolicies"] = []
    expect_deny("networkpolicy-missing", "networkpolicy-missing",
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["networkpolicies"][0]["spec"]["podSelector"] = {
        "matchLabels": {"app.kubernetes.io/name": "otra-app"}}
    expect_deny("networkpolicy-selector-mismatch",
                "networkpolicy-selector-mismatch", snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["networkpolicies"][0]["spec"]["ingress"] = [
        {"from": [{"ipBlock": {"cidr": "0.0.0.0/0"}}]}]
    expect_deny("networkpolicy-ingress-open", "networkpolicy-ingress-open",
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["networkpolicies"][0]["spec"]["egress"] = [
        {"to": [{"ipBlock": {"cidr": "0.0.0.0/0"}}]}]
    expect_deny("networkpolicy-egress-open", "networkpolicy-egress-open",
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["networkpolicies"][0]["spec"]["policyTypes"] = ["Ingress"]
    expect_deny("networkpolicy-policytypes",
                "networkpolicy-policytypes-incomplete", snapshot=snapshot)
    rendered = [d for d in good_rendered() if d["kind"] != "NetworkPolicy"]
    expect_deny("networkpolicy-missing-in-render",
                "networkpolicy-missing-in-render", rendered=rendered)

    # Storage/CSI evidence: missing, provisioner mismatch, unbound
    # claim, ReadWriteOnce-only claim, phantom CSI driver.
    expect_deny("csi-evidence-missing", "csi-evidence-missing", evidence=None)
    evidence = good_evidence(); evidence["provisioner"] = "otro.example.com"
    expect_deny("csi-provisioner-mismatch", "csi-evidence-provisioner-mismatch",
                evidence=evidence)
    evidence = good_evidence(); evidence["pvcs"] = [
        {"namespace": NS, "name": "fantasma", "phase": "Bound"}]
    expect_deny("csi-pvc-mismatch", "csi-evidence-pvc-mismatch",
                evidence=evidence)
    snapshot = good_snapshot()
    snapshot["pvcs"][0]["spec"]["accessModes"] = ["ReadWriteOnce"]
    expect_deny("csi-rwo-only", "csi-evidence-no-bound-rwop-pvc",
                snapshot=snapshot)
    evidence = good_evidence()
    evidence["provisionerKind"] = "csi"
    evidence["provisioner"] = "fantasma.csi.example.com"
    snapshot = good_snapshot()
    snapshot["storageclasses"][0]["provisioner"] = "fantasma.csi.example.com"
    expect_deny("csi-driver-absent", "csi-driver-not-present",
                evidence=evidence, snapshot=snapshot)

    # Flux renderer: exact pinning passes; ranges and bad digests fail.
    template = (HERE / "flux" / "helmrelease.yaml").read_text(encoding="utf-8")
    values = {
        "namespace": NS, "chartUrl": "oci://registry.example.invalid/charts",
        "chartVersion": "0.2.0-rc.1", "chartDigest": CHART_DIGEST,
        "imageRepository": REPO_REF, "imageDigest": IMG_DIGEST,
        "storageClass": "standard", "bootstrap": "false",
    }
    rendered_flux = gate.render_flux(template, values)
    case("flux-render-pinned",
         "__" not in rendered_flux and "0.2.0-rc.1" in rendered_flux
         and CHART_DIGEST in rendered_flux and IMG_DIGEST in rendered_flux
         and ":latest" not in rendered_flux)
    for label, mutate in (
            ("flux-range-version", {"chartVersion": ">=0.2.0"}),
            ("flux-star-version", {"chartVersion": "*"}),
            ("flux-bad-chart-digest", {"chartDigest": "sha256:xyz"}),
            ("flux-bad-image-digest", {"imageDigest": "latest"}),
            ("flux-tagged-repository", {"imageRepository": REPO_REF + ":v1"}),
            ("flux-http-chart-url", {"chartUrl": "https://example.invalid/c"})):
        bad = dict(values); bad.update(mutate)
        try:
            gate.render_flux(template, bad)
            case(label, False, "render unexpectedly succeeded")
        except gate.InputError as exc:
            case(label, True, str(exc))

    # CLI end to end over files: PROMOTE, strict DENY, missing evidence.
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        (tmp / "rendered.json").write_text(json.dumps(good_rendered()))
        (tmp / "snapshot.json").write_text(json.dumps(good_snapshot()))
        (tmp / "evidence.json").write_text(json.dumps(good_evidence()))
        base = [sys.executable, str(HERE / "check_promotion.py"), "check",
                "--rendered", str(tmp / "rendered.json"),
                "--cluster", str(tmp / "snapshot.json"),
                "--namespace", NS,
                "--expected-image-repository", REPO_REF,
                "--expected-image-digest", IMG_DIGEST,
                "--expected-chart-digest", CHART_DIGEST,
                "--observed-chart-digest", CHART_DIGEST]
        proc = subprocess.run([*base, "--csi-evidence",
                               str(tmp / "evidence.json")],
                              stdout=subprocess.PIPE, text=True, timeout=60)
        case("cli-promote", proc.returncode == 0
             and '"verdict": "PROMOTE"' in proc.stdout, proc.stdout[-200:])
        proc = subprocess.run([*base, "--strict", "--csi-evidence",
                               str(tmp / "evidence.json")],
                              stdout=subprocess.PIPE, text=True, timeout=60)
        case("cli-strict-denies", proc.returncode == 1
             and '"verdict": "DENY"' in proc.stdout)
        proc = subprocess.run(base, stdout=subprocess.PIPE, text=True,
                              timeout=60)
        case("cli-missing-csi-denies", proc.returncode == 1
             and "csi-evidence-missing" in proc.stdout)

    passed = CASE_COUNT[0] - len(FAILURES)
    print(f"RESULT passed={passed} failed={len(FAILURES)}")
    if FAILURES:
        print(f"failures: {FAILURES}")
    return 1 if FAILURES else 0


if __name__ == "__main__":
    sys.exit(main())
