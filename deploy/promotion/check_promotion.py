#!/usr/bin/env python3
"""Promotion gate for the private Kubernetes edition (HDB-304).

Decides whether a rendered private-profile release may be promoted
(installed/confirmed in its namespace). The gate is fail-closed:
any hard check that fails denies promotion. Checks and deny codes:

- image digest: the deployment image must be exactly
  ``<expected-repository>@<expected-digest>`` (no tag, no ``latest``,
  no different digest).
- chart digest: when an expected chart digest is given, the observed
  OCI chart digest must match it exactly.
- broad credentials: cluster-admin bindings, cluster-role bindings
  for the app ServiceAccount, wildcard or secret-reading RBAC rules
  bound to it, a ServiceAccount token left automounted, a privileged
  container, rendered Secret objects or unexpected Secret mounts.
- network policy: a NetworkPolicy in the target namespace must
  select the app pods, cover Ingress and Egress, and (private
  profile) deny both directions. Enforcement by the CNI is reported
  separately: known non-enforcing CNIs yield NOT_RUN, never PASS;
  ``--strict`` turns any NOT_RUN into a denial.
- CSI/storage evidence: an evidence file must name the StorageClass
  and provisioner actually observed in the cluster snapshot, with a
  Bound ReadWriteOncePod claim. A non-CSI provisioner (for example
  kind's local-path) passes provisioner verification but leaves the
  CSI-driver check NOT_RUN; a claimed CSI driver absent from the
  snapshot denies.

Inputs are JSON (rendered manifests may also be YAML when PyYAML is
available). The cluster snapshot is produced by
``gather_snapshot.py`` and carries Secret names only, never values.

Usage (check is the default subcommand)::

  python3 deploy/promotion/check_promotion.py check \\
    --expected-image-repository <repo> \\
    --expected-image-digest sha256:<64 hex> \\
    --expected-chart-digest sha256:<64 hex> \\
    --observed-chart-digest sha256:<64 hex> \\
    --rendered rendered.yaml --cluster snapshot.json \\
    --csi-evidence csi-evidence.json --namespace <ns> [--strict]

  python3 deploy/promotion/check_promotion.py render-flux \\
    --template deploy/promotion/flux/helmrelease.yaml --output flux.yaml \\
    --namespace <ns> --chart-url oci://<registry>/charts \\
    --chart-version 0.2.0-rc.1 --chart-digest sha256:<64 hex> \\
    --image-repository <repo> --image-digest sha256:<64 hex> \\
    --storage-class standard --bootstrap false

Exit 0: PROMOTE. Exit 1: DENY (a check failed, or --strict with
NOT_RUN evidence). Exit 2: input/usage error (also fail-closed).

Scope: the private profile only (one writer, deny-all network,
port-forward access, no rendered secrets). The team profile
(HDB-305) needs its own gate.
"""

import argparse
import json
import re
import sys
from pathlib import Path

DIGEST_RE = re.compile(r"^sha256:[a-f0-9]{64}$")
CHART_VERSION_RE = re.compile(r"^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$")
REPO_RE = re.compile(r"^[a-z0-9][a-z0-9.-]*(:[0-9]+)?/[a-z0-9][a-z0-9._/-]*$")
TOKEN_RE = re.compile(r"__[A-Z][A-Z0-9_]*__")
ENFORCING_CNIS = {"cilium", "calico", "canal", "weave-net"}


class InputError(Exception):
    pass


def load_documents(path):
    """Load a JSON/YAML document stream into a list of objects."""
    text = Path(path).read_text(encoding="utf-8")
    if Path(path).suffix == ".json" or text.lstrip().startswith(("{", "[")):
        try:
            data = json.loads(text)
        except json.JSONDecodeError as exc:
            raise InputError(f"{path}: invalid JSON: {exc}") from exc
        return normalize_documents(data, path)
    try:
        import yaml
    except ImportError as exc:
        raise InputError(
            f"{path}: YAML input needs PyYAML (or pass JSON)") from exc
    docs = [d for d in yaml.safe_load_all(text) if d is not None]
    return docs


def normalize_documents(data, path):
    if isinstance(data, list):
        return [d for d in data if isinstance(d, dict)]
    if isinstance(data, dict) and isinstance(data.get("items"), list):
        return [d for d in data["items"] if isinstance(d, dict)]
    if isinstance(data, dict):
        return [data]
    raise InputError(f"{path}: expected object/list documents")


def load_json_object(path, what):
    text = Path(path).read_text(encoding="utf-8")
    pieces = load_documents(path) if Path(path).suffix in (".yaml", ".yml") else None
    if pieces is not None:
        if len(pieces) != 1:
            raise InputError(f"{path}: {what} must be a single object")
        return pieces[0]
    try:
        data = json.loads(text)
    except json.JSONDecodeError as exc:
        raise InputError(f"{path}: invalid {what} JSON: {exc}") from exc
    if not isinstance(data, dict):
        raise InputError(f"{path}: {what} must be a JSON object")
    return data


def meta(obj):
    return obj.get("metadata") or {}


def items_of(snapshot, key):
    value = (snapshot or {}).get(key) or []
    if isinstance(value, dict):
        value = value.get("items") or []
    return [v for v in value if isinstance(v, dict)]


def find_kind(docs, kind):
    return [d for d in docs if d.get("kind") == kind]


def check_result(check_id, status, code, detail):
    out = {"id": check_id, "status": status, "detail": detail}
    if code:
        out["code"] = code
    return out


def split_image_ref(image):
    """Return (repository, digest, tag) for an image reference."""
    if not image or "@" not in image:
        head, sep, tail = (image or "").rpartition(":")
        if sep and "/" not in tail:
            return head, "", tail
        return image or "", "", ""
    repo, _at, digest = image.partition("@")
    last_segment = repo.rsplit("/", 1)[-1]
    tag = last_segment.rsplit(":", 1)[1] if ":" in last_segment else ""
    return repo, digest, tag


def selector_matches(selector, labels):
    """True/False applies; None when the selector cannot be evaluated."""
    selector = selector or {}
    if selector.get("matchExpressions"):
        return None
    wanted = selector.get("matchLabels") or {}
    return all((labels or {}).get(k) == v for k, v in wanted.items())


def evaluate(rendered, snapshot, csi_evidence, opts):
    """Evaluate every gate check. Pure function over parsed inputs."""
    checks = []
    namespace = opts.get("namespace") or (snapshot or {}).get("namespace")
    deployments = find_kind(rendered, "Deployment")
    deployment = deployments[0] if deployments else {}
    pod_spec = (((deployment.get("spec") or {}).get("template") or {})
                .get("spec") or {})
    pod_meta = (((deployment.get("spec") or {}).get("template") or {})
                .get("metadata") or {})
    pod_labels = pod_meta.get("labels") or {}
    if not namespace:
        namespace = meta(deployment).get("namespace")
    containers = pod_spec.get("containers") or []
    app = next((c for c in containers if c.get("name") == "hodei-boards"),
               containers[0] if containers else {})
    app_sa = pod_spec.get("serviceAccountName") or ""

    # 1. Image pinned by the expected digest.
    expected_repo = opts.get("expected_image_repository") or ""
    expected_digest = opts.get("expected_image_digest") or ""
    image = app.get("image") or ""
    repo, digest, tag = split_image_ref(image)
    if not deployments or not image:
        checks.append(check_result(
            "image-digest", "FAIL", "image-reference-missing",
            "no Deployment container image in the rendered manifests"))
    elif not DIGEST_RE.match(digest or ""):
        checks.append(check_result(
            "image-digest", "FAIL", "image-not-pinned-by-digest",
            f"image {image!r} is not a repository@sha256:<digest> "
            f"reference (tag={tag!r}); a bare tag such as 'latest' "
            "never promotes"))
    elif tag:
        checks.append(check_result(
            "image-digest", "FAIL", "image-not-pinned-by-digest",
            f"image {image!r} carries tag {tag!r} next to the digest; "
            "promotion requires repository@digest only"))
    elif expected_digest and digest != expected_digest:
        checks.append(check_result(
            "image-digest", "FAIL", "digest-mismatch",
            f"rendered digest {digest} != expected {expected_digest}"))
    elif expected_repo and repo != expected_repo:
        checks.append(check_result(
            "image-digest", "FAIL", "repository-mismatch",
            f"rendered repository {repo!r} != expected "
            f"{expected_repo!r}"))
    else:
        checks.append(check_result(
            "image-digest", "PASS", "",
            f"image={image} matches the expected repository and digest"))

    # 2. OCI chart digest pin.
    exp_chart = opts.get("expected_chart_digest") or ""
    obs_chart = opts.get("observed_chart_digest") or ""
    if exp_chart and not DIGEST_RE.match(exp_chart):
        checks.append(check_result(
            "chart-digest", "FAIL", "chart-digest-malformed",
            f"expected chart digest {exp_chart!r} is not sha256:<64 hex>"))
    elif exp_chart and not obs_chart:
        checks.append(check_result(
            "chart-digest", "FAIL", "chart-digest-missing",
            "expected chart digest given but no observed OCI chart "
            "digest was supplied (resolve it from the registry)"))
    elif exp_chart and obs_chart != exp_chart:
        checks.append(check_result(
            "chart-digest", "FAIL", "chart-digest-mismatch",
            f"observed chart digest {obs_chart} != expected {exp_chart}"))
    elif exp_chart:
        checks.append(check_result(
            "chart-digest", "PASS", "",
            f"OCI chart digest {obs_chart} matches the expected pin"))
    else:
        checks.append(check_result(
            "chart-digest", "NOT_RUN", "chart-digest-not-checked",
            "no expected chart digest supplied; the chart artifact "
            "identity was not gated"))
    ctx = {
        "namespace": namespace, "deployment": deployment,
        "pod_spec": pod_spec, "pod_labels": pod_labels,
        "app": app, "app_sa": app_sa, "containers": containers,
    }

    # 3. Broad credentials: RBAC bound to the app ServiceAccount.
    roles = {}
    for role in find_kind(rendered, "Role") + items_of(snapshot, "roles"):
        roles[("Role", meta(role).get("namespace"), meta(role).get("name"))] = role
    for role in (find_kind(rendered, "ClusterRole")
                 + items_of(snapshot, "clusterroles")):
        roles[("ClusterRole", "", meta(role).get("name"))] = role

    def rule_is_broad(rule):
        verbs = rule.get("verbs") or []
        resources = rule.get("resources") or []
        groups = rule.get("apiGroups") or []
        if "*" in verbs or "*" in resources or "*" in groups:
            return "wildcard-rule"
        secret_read = "secrets" in resources and bool(
            set(verbs) & {"get", "list", "watch", "*"})
        if secret_read:
            return "secret-read-rule"
        return ""

    def binds_app_sa(binding):
        for subject in binding.get("subjects") or []:
            if subject.get("kind") != "ServiceAccount":
                continue
            if namespace and subject.get("namespace") \
                    and subject.get("namespace") != namespace:
                continue
            if app_sa and subject.get("name") == app_sa:
                return True
            if not app_sa:
                return True
        return False

    broad_code, broad_detail = "", ""
    bindings = (find_kind(rendered, "RoleBinding")
                + find_kind(rendered, "ClusterRoleBinding")
                + items_of(snapshot, "rolebindings")
                + items_of(snapshot, "clusterrolebindings"))
    for binding in bindings:
        if not binds_app_sa(binding):
            continue
        ref = binding.get("roleRef") or {}
        bname = meta(binding).get("name")
        if ref.get("name") == "cluster-admin":
            broad_code, broad_detail = (
                "broad-credentials-cluster-admin",
                f"{binding.get('kind')} {bname} binds the app "
                "ServiceAccount to cluster-admin")
            break
        if binding.get("kind") == "ClusterRoleBinding":
            broad_code, broad_detail = (
                "broad-credentials-cluster-binding",
                f"ClusterRoleBinding {bname} binds the app "
                "ServiceAccount cluster-wide")
            break
        role = roles.get((ref.get("kind"), meta(binding).get("namespace"),
                          ref.get("name")))
        if role is None and ref.get("kind") == "ClusterRole":
            role = roles.get(("ClusterRole", "", ref.get("name")))
        for rule in (role or {}).get("rules") or []:
            why = rule_is_broad(rule)
            if why:
                broad_code = f"broad-credentials-{why}"
                broad_detail = (
                    f"{binding.get('kind')} {bname} grants a {why} "
                    f"(verbs={rule.get('verbs')} resources="
                    f"{rule.get('resources')}) to the app ServiceAccount")
                break
        if broad_code:
            break
    if broad_code:
        checks.append(check_result("no-broad-credentials", "FAIL",
                                   broad_code, broad_detail))
    else:
        checks.append(check_result(
            "no-broad-credentials", "PASS", "",
            f"no cluster-admin, cluster-wide, wildcard or secret-read "
            f"binding for ServiceAccount {app_sa!r} in namespace "
            f"{namespace!r} (rendered + snapshot scanned)"))

    # 4. ServiceAccount token must not automount.
    sa_objects = [s for s in (find_kind(rendered, "ServiceAccount")
                              + items_of(snapshot, "serviceaccounts"))
                  if meta(s).get("name") == app_sa]
    sa_auto = [meta(s).get("name") for s in sa_objects
               if s.get("automountServiceAccountToken") is True]
    if pod_spec.get("automountServiceAccountToken") is not False:
        checks.append(check_result(
            "sa-token-disabled", "FAIL",
            "sa-token-automount-not-disabled",
            "pod spec does not set automountServiceAccountToken=false "
            "(the Kubernetes default mounts a token)"))
    elif sa_auto:
        checks.append(check_result(
            "sa-token-disabled", "FAIL",
            "sa-token-automount-not-disabled",
            f"ServiceAccount {sa_auto} sets "
            "automountServiceAccountToken=true"))
    else:
        checks.append(check_result(
            "sa-token-disabled", "PASS", "",
            "automountServiceAccountToken=false at pod level and no "
            "app ServiceAccount re-enables it"))

    # 5. No privileged container posture.
    priv_code, priv_detail = "", ""
    for container in containers:
        sc = container.get("securityContext") or {}
        pod_sc = pod_spec.get("securityContext") or {}
        run_as = sc.get("runAsUser", pod_sc.get("runAsUser"))
        if sc.get("privileged") is True:
            priv_code = "privileged-container"
            priv_detail = f"container {container.get('name')} is privileged"
        elif run_as == 0:
            priv_code = "privileged-container"
            priv_detail = f"container {container.get('name')} runs as uid 0"
        elif sc.get("allowPrivilegeEscalation") is not False:
            priv_code = "privilege-escalation-allowed"
            priv_detail = (
                f"container {container.get('name')} does not set "
                "allowPrivilegeEscalation=false")
        elif (sc.get("capabilities") or {}).get("add"):
            priv_code = "privileged-container"
            priv_detail = (
                f"container {container.get('name')} adds capabilities "
                f"{sc['capabilities']['add']}")
        if priv_code:
            break
    if priv_code:
        checks.append(check_result("pod-not-privileged", "FAIL",
                                   priv_code, priv_detail))
    else:
        checks.append(check_result(
            "pod-not-privileged", "PASS", "",
            "no privileged container, no uid 0, privilege escalation "
            "disabled and no added capabilities"))

    # 6. No rendered secrets and no unexpected Secret mounts.
    allowed_secrets = set(opts.get("allowed_secret_names") or [])
    sec_code, sec_detail = "", ""
    for secret in find_kind(rendered, "Secret"):
        if secret.get("data") is not None or secret.get("stringData") is not None:
            sec_code = "rendered-secret-present"
            sec_detail = (
                f"rendered Secret {meta(secret).get('name')!r} carries "
                "data/stringData; the private chart renders none")
            break
    if not sec_code:
        volumes = {v.get("name"): v for v in pod_spec.get("volumes") or []}
        for container in containers:
            for mount in container.get("volumeMounts") or []:
                vol = volumes.get(mount.get("name")) or {}
                secret_vol = vol.get("secret") or {}
                if secret_vol.get("secretName") \
                        and secret_vol["secretName"] not in allowed_secrets:
                    sec_code = "unexpected-secret-mount"
                    sec_detail = (
                        f"volume {vol.get('name')!r} mounts Secret "
                        f"{secret_vol['secretName']!r}, not in the "
                        f"allowed set {sorted(allowed_secrets)} "
                        "(private profile mounts none)")
                    break
                if mount.get("name") == vol.get("name") \
                        and "projected" in vol:
                    for source in (vol.get("projected") or {}).get("sources") or []:
                        sname = (source.get("secret") or {}).get("name")
                        if sname and sname not in allowed_secrets:
                            sec_code = "unexpected-secret-mount"
                            sec_detail = (
                                f"projected volume mounts Secret {sname!r}, "
                                "not allowed for the private profile")
                            break
            if sec_code:
                break
            for env in container.get("env") or []:
                ref = ((env.get("valueFrom") or {}).get("secretKeyRef") or {})
                if ref.get("name") and ref["name"] not in allowed_secrets:
                    sec_code = "unexpected-secret-mount"
                    sec_detail = (
                        f"env {env.get('name')!r} reads Secret "
                        f"{ref['name']!r}, not allowed for the private profile")
                    break
            if sec_code:
                break
    if sec_code:
        checks.append(check_result("no-rendered-secrets", "FAIL",
                                   sec_code, sec_detail))
    else:
        checks.append(check_result(
            "no-rendered-secrets", "PASS", "",
            "no Secret object with data in the render and no Secret "
            "mount/env beyond the allowed names "
            f"{sorted(allowed_secrets)}"))

    # 7. NetworkPolicy applies to the app pods and denies both ways.
    rendered_np = find_kind(rendered, "NetworkPolicy")
    live_np = [n for n in items_of(snapshot, "networkpolicies")
               if not namespace or meta(n).get("namespace") in (None, namespace)]
    np_code, np_detail = "", ""
    for policy in rendered_np:
        spec = policy.get("spec") or {}
        if spec.get("ingress") or spec.get("egress"):
            np_code = "networkpolicy-not-deny-all-in-render"
            np_detail = (
                f"rendered NetworkPolicy {meta(policy).get('name')!r} "
                "has ingress/egress rules; the private profile denies both")
            break
        if not {"Ingress", "Egress"} <= set(spec.get("policyTypes") or []):
            np_code = "networkpolicy-policytypes-incomplete"
            np_detail = (
                f"rendered NetworkPolicy {meta(policy).get('name')!r} "
                f"policyTypes={spec.get('policyTypes')} do not cover "
                "Ingress and Egress")
            break
    if not np_code and not rendered_np and snapshot is not None:
        np_code = "networkpolicy-missing-in-render"
        np_detail = "no NetworkPolicy in the rendered manifests"
    applying = []
    unverifiable = False
    for policy in live_np:
        matched = selector_matches((policy.get("spec") or {}).get("podSelector"),
                                   pod_labels)
        if matched is None:
            unverifiable = True
        elif matched:
            applying.append(policy)
    if not np_code:
        if snapshot is None:
            np_code, np_detail = "networkpolicy-not-verified-live", \
                "no cluster snapshot supplied"
        elif not live_np:
            np_code, np_detail = "networkpolicy-missing", \
                f"no NetworkPolicy exists in namespace {namespace!r}"
        elif not applying and not unverifiable:
            np_code, np_detail = "networkpolicy-selector-mismatch", \
                (f"{len(live_np)} NetworkPolicy object(s) in {namespace!r}, "
                 f"none selects the app pods {pod_labels}")
        elif not applying:
            np_code, np_detail = "networkpolicy-selector-unverifiable", \
                "applying NetworkPolicy uses matchExpressions the gate " \
                "does not evaluate; promotion denied fail-closed"
        else:
            for policy in applying:
                spec = policy.get("spec") or {}
                pname = meta(policy).get("name")
                if not {"Ingress", "Egress"} <= set(spec.get("policyTypes") or []):
                    np_code = "networkpolicy-policytypes-incomplete"
                    np_detail = f"live NetworkPolicy {pname!r} policyTypes=" \
                        f"{spec.get('policyTypes')} do not cover both directions"
                    break
                if spec.get("ingress"):
                    np_code = "networkpolicy-ingress-open"
                    np_detail = f"live NetworkPolicy {pname!r} allows ingress" \
                        f" rules {spec.get('ingress')}; private profile denies"
                    break
                if spec.get("egress"):
                    np_code = "networkpolicy-egress-open"
                    np_detail = f"live NetworkPolicy {pname!r} allows egress" \
                        f" rules {spec.get('egress')}; private profile denies"
                    break
    if np_code:
        checks.append(check_result("networkpolicy-applies-and-denies",
                                   "FAIL", np_code, np_detail))
    else:
        checks.append(check_result(
            "networkpolicy-applies-and-denies", "PASS", "",
            f"NetworkPolicy applies to the app pods in {namespace!r}, "
            "covers Ingress+Egress and denies both; render matches live"))

    # 8. NetworkPolicy enforcement evidence (advisory unless --strict).
    cni = str((snapshot or {}).get("cni") or "").lower()
    if cni in ENFORCING_CNIS:
        checks.append(check_result(
            "networkpolicy-enforcement", "PASS", "",
            f"CNI {cni!r} is a known NetworkPolicy-enforcing CNI"))
    else:
        checks.append(check_result(
            "networkpolicy-enforcement", "NOT_RUN",
            "networkpolicy-enforcement-not-evidenced",
            f"CNI is {cni or 'unknown'!r}: structural policy verified, "
            "enforcement by the CNI NOT_RUN (kindnetd does not enforce "
            "NetworkPolicy); a real cluster must evidence enforcement"))

    # 9/10. Storage evidence cross-checked against the snapshot.
    if csi_evidence is None:
        checks.append(check_result(
            "storage-evidence-verified", "FAIL", "csi-evidence-missing",
            "no CSI/storage evidence supplied; promotion requires "
            "evidence naming the verified StorageClass/provisioner"))
        checks.append(check_result(
            "csi-driver-verified", "FAIL", "csi-evidence-missing",
            "no CSI/storage evidence supplied"))
    else:
        sc_name = csi_evidence.get("storageClass") or ""
        provisioner = csi_evidence.get("provisioner") or ""
        live_scs = {meta(s).get("name"): s
                    for s in items_of(snapshot, "storageclasses")}
        live_sc = live_scs.get(sc_name)
        live_pvcs = {}
        for pvc in items_of(snapshot, "pvcs"):
            live_pvcs[(meta(pvc).get("namespace"), meta(pvc).get("name"))] = pvc
        csi_code, csi_detail = "", ""
        if not sc_name or not provisioner:
            csi_code = "csi-evidence-malformed"
            csi_detail = "evidence must name storageClass and provisioner"
        elif live_sc is None:
            csi_code = "csi-evidence-provisioner-mismatch"
            csi_detail = f"StorageClass {sc_name!r} not in the cluster snapshot"
        elif live_sc.get("provisioner") != provisioner:
            csi_code = "csi-evidence-provisioner-mismatch"
            csi_detail = (
                f"evidence provisioner {provisioner!r} != snapshot "
                f"provisioner {live_sc.get('provisioner')!r} for "
                f"StorageClass {sc_name!r}")
        ev_pvcs = csi_evidence.get("pvcs") or []
        if not csi_code and not ev_pvcs:
            csi_code = "csi-evidence-no-bound-rwop-pvc"
            csi_detail = "evidence lists no PVC; a bound claim is required"
        bound_rwop = False
        if not csi_code:
            for entry in ev_pvcs:
                if not isinstance(entry, dict):
                    csi_code = "csi-evidence-malformed"
                    csi_detail = f"evidence pvc entry {entry!r} is not an object"
                    break
                key = (entry.get("namespace") or namespace, entry.get("name"))
                live = live_pvcs.get(key)
                if live is None:
                    csi_code = "csi-evidence-pvc-mismatch"
                    csi_detail = f"evidence PVC {key} not in the snapshot"
                    break
                live_spec = live.get("spec") or {}
                live_status = live.get("status") or {}
                if live_status.get("phase") != "Bound" \
                        or entry.get("phase") not in (None, "Bound"):
                    csi_code = "csi-evidence-pvc-mismatch"
                    csi_detail = f"PVC {key} phase={live_status.get('phase')} != Bound"
                    break
                if live_spec.get("storageClassName") != sc_name:
                    csi_code = "csi-evidence-pvc-mismatch"
                    csi_detail = (
                        f"PVC {key} storageClassName="
                        f"{live_spec.get('storageClassName')!r} != {sc_name!r}")
                    break
                modes = live_spec.get("accessModes") or []
                if "ReadWriteOncePod" not in modes and "ReadWriteOnce" not in modes:
                    csi_code = "csi-evidence-pvc-mismatch"
                    csi_detail = f"PVC {key} accessModes={modes} are not single-writer"
                    break
                if "ReadWriteOncePod" in modes:
                    bound_rwop = True
            if not csi_code and not bound_rwop and ev_pvcs:
                # ReadWriteOnce-only claims verify the provisioner but
                # do not evidence the RWOP path; keep it a failure so
                # the private profile promotes only on RWOP claims.
                csi_code = "csi-evidence-no-bound-rwop-pvc"
                csi_detail = ("no evidenced claim uses ReadWriteOncePod; "
                              "ReadWriteOnce-only evidence does not verify "
                              "the certified single-writer path")
        if csi_code:
            checks.append(check_result("storage-evidence-verified", "FAIL",
                                       csi_code, csi_detail))
        else:
            checks.append(check_result(
                "storage-evidence-verified", "PASS", "",
                f"StorageClass {sc_name!r} provisioner {provisioner!r} "
                f"and {len(ev_pvcs)} bound ReadWriteOncePod claim(s) "
                "match the cluster snapshot"))
        kind = str(csi_evidence.get("provisionerKind") or "").lower()
        drivers = {meta(d).get("name")
                   for d in items_of(snapshot, "csidrivers")}
        if kind == "csi":
            if provisioner in drivers:
                checks.append(check_result(
                    "csi-driver-verified", "PASS", "",
                    f"CSIDriver {provisioner!r} present in the snapshot"))
            else:
                checks.append(check_result(
                    "csi-driver-verified", "FAIL",
                    "csi-driver-not-present",
                    f"evidence claims a CSI provisioner {provisioner!r} "
                    f"absent from snapshot CSIDrivers {sorted(d for d in drivers if d)}"))
        elif csi_code:
            checks.append(check_result(
                "csi-driver-verified", "FAIL", csi_code,
                "storage evidence failed verification; CSI driver "
                "claim cannot pass either"))
        else:
            checks.append(check_result(
                "csi-driver-verified", "NOT_RUN",
                "csi-driver-not-run",
                f"provisioner {provisioner!r} is not a CSI driver; "
                "driver-level ReadWriteOncePod (NodePublish) single-"
                "writer enforcement is NOT_RUN in this environment"))

    failed = [c for c in checks if c["status"] == "FAIL"]
    not_run = [c for c in checks if c["status"] == "NOT_RUN"]
    strict = bool(opts.get("strict"))
    if failed:
        verdict = "DENY"
    elif strict and not_run:
        verdict = "DENY"
    else:
        verdict = "PROMOTE"
    result = {
        "verdict": verdict,
        "strict": strict,
        "namespace": namespace,
        "inputs": {
            "expectedImageRepository": expected_repo,
            "expectedImageDigest": expected_digest,
            "expectedChartDigest": exp_chart or None,
            "observedChartDigest": obs_chart or None,
            "allowedSecretNames": sorted(allowed_secrets),
            "csiEvidenceSupplied": csi_evidence is not None,
        },
        "checks": checks,
        "failedCodes": [c.get("code") for c in failed],
        "notRunCodes": [c.get("code") for c in not_run],
    }
    return result, ctx


def render_flux(template_text, values):
    """Render the pinned Flux example; reject any floating reference."""
    version = values.get("chartVersion") or ""
    if not CHART_VERSION_RE.match(version) \
            or any(ch in version for ch in "*^~<>="):
        raise InputError(
            f"chart version {version!r} is not an exact pinned version")
    for label, digest in (("chartDigest", values.get("chartDigest")),
                          ("imageDigest", values.get("imageDigest"))):
        if not DIGEST_RE.match(digest or ""):
            raise InputError(f"{label} {digest!r} is not sha256:<64 hex>")
    if not str(values.get("chartUrl") or "").startswith("oci://"):
        raise InputError("chartUrl must be an oci:// reference")
    repo = values.get("imageRepository") or ""
    if not REPO_RE.match(repo):
        raise InputError(f"imageRepository {repo!r} is not a bare "
                         "registry/path repository (no tag or digest)")
    rendered = template_text
    for token, value in (
            ("__NAMESPACE__", values.get("namespace")),
            ("__CHART_URL__", values.get("chartUrl")),
            ("__CHART_VERSION__", version),
            ("__CHART_DIGEST__", values.get("chartDigest")),
            ("__IMAGE_REPOSITORY__", repo),
            ("__IMAGE_DIGEST__", values.get("imageDigest")),
            ("__STORAGE_CLASS__", values.get("storageClass") or ""),
            ("__BOOTSTRAP__", values.get("bootstrap"))):
        if value is None:
            raise InputError(f"missing value for token {token}")
        rendered = rendered.replace(token, str(value))
    leftovers = TOKEN_RE.findall(rendered)
    if leftovers:
        raise InputError(f"unrendered Flux tokens remain: {leftovers}")
    for line in rendered.splitlines():
        stripped = line.strip()
        if stripped.startswith("version:") or stripped.startswith("tag:"):
            pinned = stripped.split(":", 1)[1].strip().strip("'\"")
            if not CHART_VERSION_RE.match(pinned) \
                    or any(ch in pinned for ch in "*^~<>="):
                raise InputError(f"floating version reference: {line!r}")
    return rendered


def cmd_check(args):
    rendered = load_documents(args.rendered)
    snapshot = None
    if args.cluster:
        snapshot = load_json_object(args.cluster, "cluster snapshot")
    evidence = None
    if args.csi_evidence:
        evidence = load_json_object(args.csi_evidence, "CSI evidence")
    opts = {
        "namespace": args.namespace,
        "expected_image_repository": args.expected_image_repository,
        "expected_image_digest": args.expected_image_digest,
        "expected_chart_digest": args.expected_chart_digest,
        "observed_chart_digest": args.observed_chart_digest,
        "allowed_secret_names": args.allowed_secret_name or [],
        "strict": args.strict,
    }
    result, _ctx = evaluate(rendered, snapshot, evidence, opts)
    text = json.dumps(result, indent=2, sort_keys=True) + "\n"
    if args.output:
        Path(args.output).write_text(text, encoding="utf-8")
    sys.stdout.write(text)
    return 0 if result["verdict"] == "PROMOTE" else 1


def cmd_render_flux(args):
    template = Path(args.template).read_text(encoding="utf-8")
    rendered = render_flux(template, {
        "namespace": args.namespace,
        "chartUrl": args.chart_url,
        "chartVersion": args.chart_version,
        "chartDigest": args.chart_digest,
        "imageRepository": args.image_repository,
        "imageDigest": args.image_digest,
        "storageClass": args.storage_class,
        "bootstrap": "true" if args.bootstrap else "false",
    })
    Path(args.output).write_text(rendered, encoding="utf-8")
    print(json.dumps({
        "output": args.output,
        "chartVersion": args.chart_version,
        "chartDigest": args.chart_digest,
        "image": f"{args.image_repository}@{args.image_digest}",
        "namespace": args.namespace,
    }, sort_keys=True))
    return 0


def build_parser():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command")
    check = sub.add_parser("check", help="evaluate the promotion gate")
    check.add_argument("--rendered", required=True,
                       help="rendered manifests (.yaml or .json)")
    check.add_argument("--cluster", help="cluster snapshot JSON")
    check.add_argument("--csi-evidence", help="storage/CSI evidence JSON")
    check.add_argument("--namespace")
    check.add_argument("--expected-image-repository")
    check.add_argument("--expected-image-digest")
    check.add_argument("--expected-chart-digest")
    check.add_argument("--observed-chart-digest")
    check.add_argument("--allowed-secret-name", action="append", default=[])
    check.add_argument("--strict", action="store_true",
                       help="deny when any check is NOT_RUN")
    check.add_argument("--output", help="also write the verdict JSON here")
    check.set_defaults(func=cmd_check)
    flux = sub.add_parser("render-flux", help="render the pinned Flux example")
    flux.add_argument("--template", required=True)
    flux.add_argument("--output", required=True)
    flux.add_argument("--namespace", required=True)
    flux.add_argument("--chart-url", required=True)
    flux.add_argument("--chart-version", required=True)
    flux.add_argument("--chart-digest", required=True)
    flux.add_argument("--image-repository", required=True)
    flux.add_argument("--image-digest", required=True)
    flux.add_argument("--storage-class", default="")
    flux.add_argument("--bootstrap", action="store_true",
                      help="first install on an empty volume only")
    flux.set_defaults(func=cmd_render_flux)
    return parser


def main(argv=None):
    args = build_parser().parse_args(argv)
    if not getattr(args, "func", None):
        # Bare invocation means `check` with operator-supplied flags.
        argv = list(sys.argv[1:] if argv is None else argv)
        args = build_parser().parse_args(["check", *argv])
    try:
        return args.func(args)
    except (InputError, OSError) as exc:
        print(f"DENY input-error: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
