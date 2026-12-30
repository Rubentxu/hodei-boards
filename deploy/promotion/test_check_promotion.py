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
        {"apiVersion": "v1", "kind": "Service",
         "metadata": {"name": SA_NAME, "namespace": NS},
         "spec": {"type": "ClusterIP",
                  "selector": dict(LABELS),
                  "ports": [{"name": "http", "port": 6420,
                             "targetPort": "http", "protocol": "TCP"}]}},
        {"apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy",
         "metadata": {"name": SA_NAME, "namespace": NS},
         "spec": {"podSelector": {"matchLabels": dict(LABELS)},
                  "policyTypes": ["Ingress", "Egress"],
                  "ingress": [], "egress": []}},
        {"apiVersion": "apps/v1", "kind": "Deployment",
         "metadata": {"name": SA_NAME, "namespace": NS},
         "spec": {"replicas": 1, "template": {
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
    rendered = good_rendered()
    by_kind = {d["kind"]: d for d in rendered}
    return {
        "namespace": NS, "cni": "kindnetd",
        "networkpolicies": [copy.deepcopy(by_kind["NetworkPolicy"])],
        "deployments": [copy.deepcopy(by_kind["Deployment"])],
        "services": [copy.deepcopy(by_kind["Service"])],
        "roles": [], "clusterroles": [{
            "kind": "ClusterRole", "metadata": {"name": "cluster-admin"},
            "rules": [{"apiGroups": ["*"], "resources": ["*"],
                       "verbs": ["*"]}]}],
        "rolebindings": [],
        # Platform bootstrap bindings present in every fresh cluster.
        "clusterrolebindings": [
            {"kind": "ClusterRoleBinding",
             "metadata": {"name": "cluster-admin"},
             "roleRef": {"kind": "ClusterRole", "name": "cluster-admin"},
             "subjects": [{"kind": "Group", "name": "system:masters"}]},
            {"kind": "ClusterRoleBinding",
             "metadata": {"name": "kubeadm:cluster-admins"},
             "roleRef": {"kind": "ClusterRole", "name": "cluster-admin"},
             "subjects": [{"kind": "Group",
                           "name": "kubeadm:cluster-admins"}]},
            {"kind": "ClusterRoleBinding",
             "metadata": {"name": "system:kube-controller-manager"},
             "roleRef": {"kind": "ClusterRole",
                         "name": "system:kube-controller-manager"},
             "subjects": [{"kind": "User",
                           "name": "system:kube-controller-manager"}]}],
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
        "observed_chart_digest": "",
        "chart_digest_derived": CHART_DIGEST,
        "chart_digest_source": "registry",
        "allowed_secret_names": [], "strict": False, "lab_mode": False,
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


def expect_promote(name, **kwargs):
    result = evaluate(**kwargs)
    case(name, result["verdict"].startswith("PROMOTE"),
         f"verdict={result['verdict']} codes={sorted(verdict_codes(result))}")
    return result


def full_enforcement_evidence_ns(ns=NS):
    """Schema-complete enforcement evidence (bound fields)."""
    return {
        "result": "denied", "namespace": ns,
        "context": "kind-hdb337",
        "target": {"ip": "10.244.0.7", "pod": "hdb337-target"},
        "port": 6420,
        "source": {"pod": "hdb337-probe", "outsideSelector": True,
                   "labels": {"app": "hdb337-probe"}},
        "attempts": 30, "timeoutSecondsPerAttempt": 3,
        "startedAt": "2026-12-30T00:00:00Z",
        "finishedAt": "2026-12-30T00:02:30Z",
        "detail": "30 attempts timed out",
    }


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
    opts = good_opts(); opts["chart_digest_derived"] = "sha256:" + "9" * 64
    expect_deny("chart-digest-mismatch", "chart-digest-mismatch", opts=opts)
    opts = good_opts(); opts["chart_digest_derived"] = ""
    expect_deny("chart-digest-missing", "chart-digest-not-derived", opts=opts)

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

    # HDB-337 #1: expected flags mandatory in normal mode; lab mode
    # explicit and recorded, never silent; caller chart digest untrusted.
    opts = good_opts(); opts["expected_image_digest"] = ""
    expect_deny("missing-expected-image-digest",
                "expected-image-digest-missing", opts=opts)
    opts = good_opts(); opts["expected_image_repository"] = ""
    expect_deny("missing-expected-image-repository",
                "expected-image-repository-missing", opts=opts)
    opts = good_opts(); opts["expected_chart_digest"] = ""
    expect_deny("missing-expected-chart-digest",
                "expected-chart-digest-missing", opts=opts)
    opts = good_opts()
    opts["chart_digest_derived"] = ""; opts["chart_digest_source"] = "caller"
    opts["observed_chart_digest"] = CHART_DIGEST
    expect_deny("caller-chart-digest-not-derived",
                "chart-digest-not-derived", opts=opts)
    opts = good_opts()
    opts.update({"lab_mode": True, "expected_image_repository": "",
                 "expected_image_digest": "", "expected_chart_digest": "",
                 "chart_digest_derived": "", "observed_chart_digest": ""})
    lab_result = expect_promote("lab-mode-promotes-recorded", opts=opts)
    case("lab-mode-recorded-in-verdict",
         lab_result.get("labMode") is True
         and lab_result.get("verdict") == "PROMOTE-LAB"
         and "lab-mode-explicit" in verdict_codes(lab_result),
         f"labMode={lab_result.get('labMode')} "
         f"verdict={lab_result.get('verdict')}")
    opts_strict_lab = dict(opts); opts_strict_lab["strict"] = True
    expect_deny("lab-mode-strict-denies", "lab-mode-explicit",
                opts=opts_strict_lab)

    # HDB-337 #2: Group/User privileged bindings deny; narrow pass.
    snapshot = good_snapshot()
    snapshot["clusterrolebindings"] = [{
        "kind": "ClusterRoleBinding", "metadata": {"name": "grp-admin"},
        "roleRef": {"kind": "ClusterRole", "name": "cluster-admin"},
        "subjects": [{"kind": "Group", "name": "system:masters"}]}]
    expect_deny("group-cluster-admin-binding",
                "broad-credentials-group-binding", snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["clusterroles"] = [{
        "kind": "ClusterRole", "metadata": {"name": "wide"},
        "rules": [{"apiGroups": [""], "resources": ["pods"],
                   "verbs": ["*"]}]}]
    snapshot["rolebindings"] = [{
        "kind": "RoleBinding", "metadata": {"name": "usr-wide",
                                            "namespace": NS},
        "roleRef": {"kind": "ClusterRole", "name": "wide"},
        "subjects": [{"kind": "User", "name": "operator@example.invalid"}]}]
    expect_deny("user-privileged-binding",
                "broad-credentials-user-binding", snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["roles"] = [{
        "kind": "Role", "metadata": {"name": "narrow", "namespace": NS},
        "rules": [{"apiGroups": [""], "resources": ["configmaps"],
                   "verbs": ["get"]}]}]
    snapshot["rolebindings"] = [{
        "kind": "RoleBinding", "metadata": {"name": "grp-narrow",
                                            "namespace": NS},
        "roleRef": {"kind": "Role", "name": "narrow"},
        "subjects": [{"kind": "Group", "name": "viewers"}]}]
    expect_promote("group-narrow-binding-promotes", snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["clusterrolebindings"] = [{
        "kind": "ClusterRoleBinding", "metadata": {"name": "cluster-admin"},
        "roleRef": {"kind": "ClusterRole", "name": "cluster-admin"},
        "subjects": [{"kind": "Group", "name": "system:masters"}]}]
    expect_promote("bootstrap-cluster-admin-binding-promotes",
                   snapshot=snapshot)
    # Goldfish bypass probes: a platform NAME alone exempts nothing.
    snapshot = good_snapshot()
    snapshot["clusterrolebindings"] = [{
        "kind": "ClusterRoleBinding", "metadata": {"name": "cluster-admin"},
        "roleRef": {"kind": "ClusterRole", "name": "cluster-admin"},
        "subjects": [{"kind": "Group", "name": "system:masters"},
                     {"kind": "Group", "name": "attackers"}]}]
    expect_deny("bootstrap-name-extra-subject-denies",
                "broad-credentials-group-binding", snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["rolebindings"] = [{
        "kind": "RoleBinding",
        "metadata": {"name": "cluster-admin", "namespace": NS},
        "roleRef": {"kind": "ClusterRole", "name": "cluster-admin"},
        "subjects": [{"kind": "Group", "name": "system:masters"}]}]
    expect_deny("bootstrap-name-rolebinding-denies",
                "broad-credentials-group-binding", snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["clusterrolebindings"] = [{
        "kind": "ClusterRoleBinding",
        "metadata": {"name": "system:monitoring"},
        "roleRef": {"kind": "ClusterRole", "name": "cluster-admin"},
        "subjects": [{"kind": "User", "name": "attacker@example.invalid"}]}]
    expect_deny("bootstrap-name-wrong-roleuser-denies",
                "broad-credentials-user-binding", snapshot=snapshot)

    # HDB-337 #2: envFrom.secretRef, host namespaces, init/ephemeral.
    rendered = good_rendered()
    app_container(rendered)["envFrom"] = [
        {"secretRef": {"name": "operator-creds"}}]
    expect_deny("envfrom-secret-ref", "unexpected-secret-envfrom",
                rendered=rendered)
    rendered = good_rendered()
    app_container(rendered)["envFrom"] = [{"secretRef": {"name": "mi-secret"}}]
    opts = good_opts(); opts["allowed_secret_names"] = ["mi-secret"]
    snapshot = good_snapshot()
    snapshot["deployments"][0]["spec"]["template"]["spec"][
        "containers"][0]["envFrom"] = [
        {"secretRef": {"name": "mi-secret"}}]
    expect_promote("envfrom-allowed-secret-promotes", rendered=rendered,
                   snapshot=snapshot, opts=opts)
    rendered = good_rendered()
    pod_spec(rendered)["hostNetwork"] = True
    expect_deny("host-network", "host-namespaces-shared", rendered=rendered)
    rendered = good_rendered()
    pod_spec(rendered)["hostPID"] = True
    expect_deny("host-pid", "host-namespaces-shared", rendered=rendered)
    rendered = good_rendered()
    app_container(rendered)["securityContext"]["privileged"] = True
    pod_spec(rendered)["initContainers"] = [{
        "name": "init", "image": f"{REPO_REF}@{IMG_DIGEST}",
        "securityContext": {"privileged": True,
                            "allowPrivilegeEscalation": False}}]
    expect_deny("init-container-privileged", "privileged-container",
                rendered=rendered)
    rendered = good_rendered()
    pod_spec(rendered)["initContainers"] = [{
        "name": "init", "image": f"{REPO_REF}@{IMG_DIGEST}",
        "securityContext": {"runAsUser": 10001}}]
    expect_deny("init-container-escalation", "privilege-escalation-allowed",
                rendered=rendered)
    rendered = good_rendered()
    pod_spec(rendered)["ephemeralContainers"] = [{
        "name": "debug", "image": f"{REPO_REF}@{IMG_DIGEST}",
        "securityContext": {"privileged": True,
                            "allowPrivilegeEscalation": False}}]
    expect_deny("ephemeral-container-privileged", "privileged-container",
                rendered=rendered)

    # HDB-337 #3: live Deployment cross (replicas/image/volumes/missing).
    snapshot = good_snapshot()
    snapshot["deployments"][0]["spec"]["replicas"] = 2
    expect_deny("live-replicas-mismatch",
                "deployment-live-replicas-mismatch", snapshot=snapshot)
    snapshot = good_snapshot()
    live_app = snapshot["deployments"][0]["spec"]["template"]["spec"]["containers"][0]
    live_app["image"] = f"{REPO_REF}@{OTHER_DIGEST}"
    expect_deny("live-image-mismatch", "deployment-live-image-mismatch",
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["deployments"][0]["spec"]["template"]["spec"]["volumes"][0] = {
        "name": "data", "persistentVolumeClaim": {"claimName": "otro-claim"}}
    expect_deny("live-volumes-mismatch", "deployment-live-volumes-mismatch",
                snapshot=snapshot)
    snapshot = good_snapshot(); snapshot["deployments"] = []
    expect_deny("live-deployment-missing", "deployment-live-missing",
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["deployments"][0]["spec"]["template"]["spec"][
        "containers"][0]["securityContext"]["privileged"] = True
    expect_deny("live-privileged-drift-denies",
                "deployment-live-security-context-mismatch",
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["deployments"][0]["spec"]["template"]["spec"][
        "containers"][0]["envFrom"] = [
        {"secretRef": {"name": "operator-creds"}}]
    expect_deny("live-envfrom-drift-denies",
                "deployment-live-env-mismatch", snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["deployments"][0]["spec"]["template"]["spec"][
        "imagePullSecrets"] = [{"name": "extra-pull-secret"}]
    expect_deny("live-imagepullsecrets-drift-denies",
                "deployment-live-imagepullsecrets-mismatch",
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["deployments"][0]["spec"]["template"]["spec"][
        "securityContext"]["runAsUser"] = 0
    expect_deny("live-pod-runasuser0-drift-denies",
                "deployment-live-pod-security-context-mismatch",
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["deployments"][0]["spec"]["template"]["spec"][
        "securityContext"]["seccompProfile"] = {"type": "Unconfined"}
    expect_deny("live-pod-seccomp-drift-denies",
                "deployment-live-pod-security-context-mismatch",
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["deployments"][0]["spec"]["template"]["spec"][
        "containers"][0]["securityContext"]["seccompProfile"] = {
        "type": "Unconfined"}
    expect_deny("live-container-seccomp-drift-denies",
                "deployment-live-security-context-mismatch",
                snapshot=snapshot)
    rendered = [d for d in good_rendered() if d["kind"] != "Service"]
    rendered.append({
        "apiVersion": "v1", "kind": "Service",
        "metadata": {"name": SA_NAME, "namespace": NS},
        "spec": {"type": "NodePort", "selector": dict(LABELS),
                 "ports": [{"name": "http", "port": 6420, "nodePort": 30420}]}})
    expect_deny("rendered-nodeport", "service-nodeport-exposed",
                rendered=rendered)
    rendered = [d for d in good_rendered() if d["kind"] != "Service"]
    rendered.append({
        "apiVersion": "v1", "kind": "Service",
        "metadata": {"name": SA_NAME, "namespace": NS,
                     "annotations": {
                         "hodei-boards/promotion-allow-nodeport": "true",
                         "hodei-boards/promotion-allow-nodeport-reason":
                             "laboratorio declarado en el render"}},
        "spec": {"type": "NodePort", "selector": dict(LABELS),
                 "ports": [{"name": "http", "port": 6420, "nodePort": 30420}]}})
    snapshot = good_snapshot()
    snapshot["services"] = [copy.deepcopy(rendered[-1])]
    expect_deny("annotated-nodeport-still-denies",
                "service-nodeport-exposed", rendered=rendered,
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["services"][0]["spec"]["type"] = "NodePort"
    snapshot["services"][0]["spec"]["ports"][0]["nodePort"] = 30420
    expect_deny("live-nodeport", "service-nodeport-exposed",
                snapshot=snapshot)
    snapshot = good_snapshot(); del snapshot["services"]
    expect_deny("services-snapshot-missing", "service-snapshot-missing",
                snapshot=snapshot)

    # HDB-337 #3/#4: rendered NP selector, live==rendered cross,
    # enforcement PASS only with real-traffic denial evidence.
    rendered = good_rendered()
    for doc in rendered:
        if doc["kind"] == "NetworkPolicy":
            doc["spec"]["podSelector"] = {
                "matchLabels": {"app.kubernetes.io/name": "otra-app"}}
    snapshot = good_snapshot()
    snapshot["networkpolicies"][0]["spec"]["podSelector"] = {
        "matchLabels": {"app.kubernetes.io/name": "otra-app"}}
    expect_deny("rendered-np-selector-mismatch",
                "networkpolicy-rendered-selector-mismatch",
                rendered=rendered)
    snapshot = good_snapshot()
    snapshot["networkpolicies"][0]["metadata"]["name"] = "renombrada"
    expect_deny("live-np-renamed-differs",
                "networkpolicy-live-differs-from-rendered",
                snapshot=snapshot)
    snapshot = good_snapshot(); snapshot["cni"] = "cilium"
    result = evaluate(snapshot=snapshot)
    enf = next(c for c in result["checks"]
               if c["id"] == "networkpolicy-enforcement")
    case("cni-name-alone-never-passes-enforcement",
         enf["status"] == "NOT_RUN"
         and enf.get("code") == "networkpolicy-enforcement-not-evidenced"
         and result["verdict"] == "PROMOTE",
         f"status={enf['status']} verdict={result['verdict']}")
    snapshot = good_snapshot()
    snapshot["networkpolicyEnforcement"] = {
        "result": "denied", "detail": "probe UDP/TCP denied in evidence"}
    expect_deny("bare-denied-evidence-rejected",
                "networkpolicy-enforcement-evidence-malformed",
                snapshot=snapshot)
    snapshot = good_snapshot()
    allowed_ev = full_enforcement_evidence_ns()
    allowed_ev["result"] = "allowed"
    snapshot["networkpolicyEnforcement"] = allowed_ev
    expect_deny("allowed-traffic-fails-always",
                "networkpolicy-enforcement-allowed", snapshot=snapshot)
    snapshot = good_snapshot()
    incomplete_ev = full_enforcement_evidence_ns()
    del incomplete_ev["attempts"]
    snapshot["networkpolicyEnforcement"] = incomplete_ev
    expect_deny("incomplete-enforcement-schema-rejected",
                "networkpolicy-enforcement-evidence-malformed",
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["networkpolicyEnforcement"] = \
        full_enforcement_evidence_ns(ns="otro-namespace")
    expect_deny("enforcement-namespace-mismatch-rejected",
                "networkpolicy-enforcement-evidence-malformed",
                snapshot=snapshot)
    snapshot = good_snapshot()
    snapshot["networkpolicyEnforcement"] = full_enforcement_evidence_ns()
    result = evaluate(snapshot=snapshot)
    enf = next(c for c in result["checks"]
               if c["id"] == "networkpolicy-enforcement")
    case("traffic-denial-evidence-passes-enforcement",
         enf["status"] == "PASS", f"status={enf['status']}")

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

    # CLI end to end over files: PROMOTE (chart digest derived from
    # a loopback registry stub), strict DENY, missing evidence,
    # caller-only chart digest denied in normal mode, lab recorded.
    import hashlib
    import threading
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

    STUB_BODY = b"{}"
    STUB_DIGEST = "sha256:" + hashlib.sha256(STUB_BODY).hexdigest()

    class ChartRegistryStub(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def _manifest(self):
            # /v2/fake/ asserts CHART_DIGEST in the header while
            # serving {} -- the gate must reject header!=body digest.
            header = CHART_DIGEST if self.path.startswith("/v2/fake/") \
                else STUB_DIGEST
            self.send_response(200)
            self.send_header("Content-Type",
                             "application/vnd.oci.image.manifest.v1+json")
            self.send_header("Docker-Content-Digest", header)
            self.send_header("Content-Length", str(len(STUB_BODY)))
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(STUB_BODY)

        do_HEAD = _manifest
        do_GET = _manifest

    stub = ThreadingHTTPServer(("127.0.0.1", 0), ChartRegistryStub)
    threading.Thread(target=stub.serve_forever, daemon=True).start()
    manifest_url = (f"http://127.0.0.1:{stub.server_address[1]}"
                    "/v2/charts/hodei-boards/manifests/0.2.0-rc.1")
    fake_url = (f"http://127.0.0.1:{stub.server_address[1]}"
                "/v2/fake/charts/hodei-boards/manifests/0.2.0-rc.1")
    try:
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
                    "--expected-chart-digest", STUB_DIGEST,
                    "--chart-manifest-url", manifest_url]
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
            caller_only = [a for a in base
                           if a not in ("--chart-manifest-url", manifest_url)]
            caller_only += ["--observed-chart-digest", CHART_DIGEST,
                            "--csi-evidence", str(tmp / "evidence.json")]
            proc = subprocess.run(caller_only, stdout=subprocess.PIPE,
                                  text=True, timeout=60)
            case("cli-caller-chart-digest-denied", proc.returncode == 1
                 and "chart-digest-not-derived" in proc.stdout,
                 proc.stdout[-200:])
            lab_base = [sys.executable, str(HERE / "check_promotion.py"),
                        "check", "--lab-mode",
                        "--rendered", str(tmp / "rendered.json"),
                        "--cluster", str(tmp / "snapshot.json"),
                        "--namespace", NS,
                        "--csi-evidence", str(tmp / "evidence.json")]
            proc = subprocess.run(lab_base, stdout=subprocess.PIPE,
                                  text=True, timeout=60)
            case("cli-lab-mode-recorded-promote", proc.returncode == 0
                 and '"labMode": true' in proc.stdout
                 and '"verdict": "PROMOTE-LAB"' in proc.stdout,
                 proc.stdout[-200:])
            fake_base = [a if a != manifest_url else fake_url for a in base]
            proc = subprocess.run(
                [*fake_base, "--csi-evidence",
                 str(tmp / "evidence.json")],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                text=True, timeout=60)
            case("cli-fake-registry-header-body-mismatch",
                 proc.returncode == 2
                 and "body digest" in (proc.stderr or ""),
                 (proc.stderr or "")[-200:])
    finally:
        stub.shutdown()

    passed = CASE_COUNT[0] - len(FAILURES)
    print(f"RESULT passed={passed} failed={len(FAILURES)}")
    if FAILURES:
        print(f"failures: {FAILURES}")
    return 1 if FAILURES else 0


if __name__ == "__main__":
    sys.exit(main())
