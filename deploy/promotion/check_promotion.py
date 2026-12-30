#!/usr/bin/env python3
"""Promotion gate for the private Kubernetes edition (HDB-304).

Hardened in HDB-337. Decides whether a rendered private-profile
release may be promoted (installed/confirmed in its namespace).
The gate is fail-closed: any hard check that fails denies
promotion. Checks and deny codes:

- expected flags: in normal mode the expected image repository,
  image digest and chart digest are mandatory, and the observed
  chart digest must be derived by the gate itself from the OCI
  registry (``--chart-manifest-url``), never trusted from the
  caller's variable. ``--lab-mode`` is the only way to skip a pin;
  it is recorded in the verdict (``labMode`` plus a NOT_RUN check,
  verdict ``PROMOTE-LAB``) and never promotes silently. Consumers
  must reject ``labMode=true`` / ``PROMOTE-LAB`` for real
  promotions: rc=0 alone does NOT mean a real promotion.
- image digest: the deployment image must be exactly
  ``<expected-repository>@<expected-digest>`` (no tag, no ``latest``,
  no different digest).
- chart digest: the registry-derived OCI chart digest must match
  the expected pin exactly.
- broad credentials: cluster-admin bindings, cluster-wide bindings
  and wildcard/secret-reading RBAC bound to the app ServiceAccount
  (subjects ``ServiceAccount``) or privileged bindings for
  ``Group``/``User`` subjects (including ``system:masters``), a
  ServiceAccount token left automounted, a privileged app,
  init or ephemeral container, hostNetwork/hostPID/hostIPC,
  rendered Secret objects or unexpected Secret mounts
  (``envFrom.secretRef`` included).
- live cross-checks: the live Deployment must match the rendered
  one (image by digest, replicas, volumes, ServiceAccount,
  per-container securityContext/env/envFrom and imagePullSecrets)
  and the live NetworkPolicy must match the rendered one (name,
  selector and rules); rendered services and live services must
  not expose NodePort -- no annotation can justify it.
- network policy: a NetworkPolicy in the target namespace must
  select the app pods, cover Ingress and Egress, and (private
  profile) deny both directions. Enforcement passes only with
  schema-bound real-traffic denial evidence; an observed allowed
  probe or malformed evidence FAILs in every mode; a CNI or
  DaemonSet name never yields PASS. ``--strict`` turns any
  NOT_RUN into a denial. The evidence file is an operator
  attestation the gate cannot verify cryptographically.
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
    --chart-manifest-url https://<registry>/v2/<repo>/manifests/<ref> \\
    --rendered rendered.yaml --cluster snapshot.json \\
    --csi-evidence csi-evidence.json --namespace <ns> [--strict]

  # Laboratory only (recorded in the verdict, never silent):
  python3 deploy/promotion/check_promotion.py check --lab-mode ...

  python3 deploy/promotion/check_promotion.py render-flux \\
    --template deploy/promotion/flux/helmrelease.yaml --output flux.yaml \\
    --namespace <ns> --chart-url oci://<registry>/charts \\
    --chart-version 0.2.0-rc.1 --chart-digest sha256:<64 hex> \\
    --image-repository <repo> --image-digest sha256:<64 hex> \\
    --storage-class standard --bootstrap false

Exit 0: PROMOTE (or PROMOTE-LAB in lab mode -- reject it for real
promotions). Exit 1: DENY (a check failed, or --strict with
NOT_RUN evidence). Exit 2: input/usage error (also fail-closed).

Scope: the private profile only (one writer, deny-all network,
port-forward access, no rendered secrets). The team profile
(HDB-305) needs its own gate.
"""

import argparse
import json
import re
import sys
import urllib.error
import urllib.request
from pathlib import Path

DIGEST_RE = re.compile(r"^sha256:[a-f0-9]{64}$")
CHART_VERSION_RE = re.compile(r"^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$")
REPO_RE = re.compile(r"^[a-z0-9][a-z0-9.-]*(:[0-9]+)?/[a-z0-9][a-z0-9._/-]*$")
TOKEN_RE = re.compile(r"__[A-Z][A-Z0-9_]*__")
NODEPORT_ALLOW_ANNOTATION = "hodei-boards/promotion-allow-nodeport"
# Exact platform bootstrap tuples observed in fresh kind/kubeadm
# clusters: name -> (roleRef kind, roleRef name, exact subjects).
# A live ClusterRoleBinding is exempt from the Group/User privileged
# check ONLY on an exact tuple match (owning kind, name, roleRef and
# complete subject set). ANY deviation -- an extra subject, a
# RoleBinding instead of a ClusterRoleBinding, a different roleRef,
# or a name outside this map -- denies. A binding name alone never
# exempts anything: names are NOT unique across kinds/namespaces and
# an attacker-controlled binding can reuse a platform name in a
# different scope or with added subjects.
def _bsubjects(*subjects):
    return frozenset(subjects)


PLATFORM_BOOTSTRAP_BINDINGS = {
    "cluster-admin": ("ClusterRole", "cluster-admin",
                      _bsubjects(("Group", "system:masters", ""))),
    "kubeadm:apiserver-kubelet-client": (
        "ClusterRole", "system:kubelet-api-admin",
        _bsubjects(("User", "kube-apiserver-kubelet-client", ""))),
    "kubeadm:cluster-admins": ("ClusterRole", "cluster-admin",
                               _bsubjects(("Group",
                                           "kubeadm:cluster-admins", ""))),
    "kubeadm:get-nodes": (
        "ClusterRole", "kubeadm:get-nodes",
        _bsubjects(("Group",
                    "system:bootstrappers:kubeadm:default-node-token", ""))),
    "kubeadm:kubelet-bootstrap": (
        "ClusterRole", "system:node-bootstrapper",
        _bsubjects(("Group",
                    "system:bootstrappers:kubeadm:default-node-token", ""))),
    "kubeadm:node-autoapprove-bootstrap": (
        "ClusterRole",
        "system:certificates.k8s.io:certificatesigningrequests:nodeclient",
        _bsubjects(("Group",
                    "system:bootstrappers:kubeadm:default-node-token", ""))),
    "kubeadm:node-autoapprove-certificate-rotation": (
        "ClusterRole",
        "system:certificates.k8s.io:certificatesigningrequests:selfnodeclient",
        _bsubjects(("Group", "system:nodes", ""))),
    "system:basic-user": ("ClusterRole", "system:basic-user",
                          _bsubjects(("Group", "system:authenticated", ""))),
    "system:cluster-trust-bundle-discovery": (
        "ClusterRole", "system:cluster-trust-bundle-discovery",
        _bsubjects(("Group", "system:serviceaccounts", ""))),
    "system:discovery": ("ClusterRole", "system:discovery",
                         _bsubjects(("Group", "system:authenticated", ""))),
    "system:kube-controller-manager": (
        "ClusterRole", "system:kube-controller-manager",
        _bsubjects(("User", "system:kube-controller-manager", ""))),
    "system:kube-scheduler": (
        "ClusterRole", "system:kube-scheduler",
        _bsubjects(("User", "system:kube-scheduler", ""))),
    "system:monitoring": ("ClusterRole", "system:monitoring",
                          _bsubjects(("Group", "system:monitoring", ""))),
    "system:node-proxier": ("ClusterRole", "system:node-proxier",
                            _bsubjects(("User", "system:kube-proxy", ""))),
    "system:public-info-viewer": (
        "ClusterRole", "system:public-info-viewer",
        _bsubjects(("Group", "system:authenticated", ""),
                   ("Group", "system:unauthenticated", ""))),
    "system:service-account-issuer-discovery": (
        "ClusterRole", "system:service-account-issuer-discovery",
        _bsubjects(("Group", "system:serviceaccounts", ""))),
    "system:volume-scheduler": ("ClusterRole", "system:volume-scheduler",
                                _bsubjects(("User",
                                            "system:kube-scheduler", ""))),
}


def is_platform_bootstrap_binding(binding, is_rendered):
    """True only on an exact platform tuple match (live CRBs only)."""
    if is_rendered or binding.get("kind") != "ClusterRoleBinding":
        return False
    expected = PLATFORM_BOOTSTRAP_BINDINGS.get(
        (binding.get("metadata") or {}).get("name"))
    if expected is None:
        return False
    ref = binding.get("roleRef") or {}
    if (ref.get("kind"), ref.get("name")) != (expected[0], expected[1]):
        return False
    subjects = frozenset(
        (s.get("kind") or "", s.get("name") or "",
         s.get("namespace") or "")
        for s in binding.get("subjects") or [])
    return subjects == expected[2]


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


def fetch_chart_digest_from_registry(manifest_url):
    """Derive the OCI chart digest from the registry manifest body.

    GETs the manifest and digests the served bytes
    (``sha256:<body>``); when the registry also sends a
    ``Docker-Content-Digest`` header it must agree with the body
    digest, so a fake registry cannot assert the expected digest
    in a header while serving different bytes. The digest never
    comes from a caller variable. GET is mandatory: a registry
    that refuses GET (405) or serves an empty body fails closed
    (input error) -- there is no header-only fallback.
    """
    import hashlib
    headers = {"Accept": "application/vnd.oci.image.manifest.v1+json, "
                         "application/vnd.docker.distribution.manifest.v2+json"}
    try:
        request = urllib.request.Request(manifest_url, method="GET",
                                         headers=headers)
        with urllib.request.urlopen(request, timeout=30) as response:
            body = response.read()
            header = (response.headers.get("Docker-Content-Digest")
                      or response.headers.get("docker-content-digest")
                      or "").strip()
    except urllib.error.HTTPError as exc:
        raise InputError(
            f"chart manifest registry read failed for {manifest_url}: "
            f"HTTP {exc.code}") from exc
    except (urllib.error.URLError, OSError) as exc:
        raise InputError(
            f"chart manifest registry read failed for {manifest_url}: "
            f"{exc}") from exc
    if not body:
        raise InputError(
            f"registry response for {manifest_url} has an empty "
            "manifest body; refusing a header-only digest assertion")
    body_digest = "sha256:" + hashlib.sha256(body).hexdigest()
    if header and header != body_digest:
        raise InputError(
            f"registry response for {manifest_url} header digest "
            f"{header!r} != body digest {body_digest!r}; refusing "
            "to trust a header-only assertion")
    return body_digest


def all_container_entries(pod_spec_obj):
    """Yield (kind-label, container) for app/init/ephemeral containers."""
    entries = []
    for container in pod_spec_obj.get("containers") or []:
        entries.append(("container", container))
    for container in pod_spec_obj.get("initContainers") or []:
        entries.append(("initContainer", container))
    for container in pod_spec_obj.get("ephemeralContainers") or []:
        entries.append(("ephemeralContainer", container))
    return entries


def volume_claim_map(pod_spec_obj):
    """Map volume name -> (source-kind, referenced-name) for cross-checks."""
    out = {}
    for volume in pod_spec_obj.get("volumes") or []:
        name = volume.get("name") or ""
        if "persistentVolumeClaim" in volume:
            out[name] = ("persistentVolumeClaim",
                         (volume.get("persistentVolumeClaim") or {})
                         .get("claimName"))
        elif "secret" in volume:
            out[name] = ("secret", (volume.get("secret") or {})
                         .get("secretName"))
        elif "projected" in volume:
            sources = []
            for source in (volume.get("projected") or {}).get("sources") or []:
                if "secret" in source:
                    sources.append(("secret",
                                    (source.get("secret") or {}).get("name")))
                elif "configMap" in source:
                    sources.append(("configMap",
                                    (source.get("configMap") or {}).get("name")))
            out[name] = ("projected", tuple(sorted(sources, key=repr)))
        else:
            out[name] = ("other", None)
    return out


def _seccomp_tuple(sc_owner):
    profile = sc_owner.get("seccompProfile") or {}
    return (profile.get("type"), profile.get("localhostRef"))


def container_security_tuple(container):
    """Privilege-relevant securityContext fields of one container."""
    sc = container.get("securityContext") or {}
    caps = sc.get("capabilities") or {}
    return (sc.get("privileged"), sc.get("runAsUser"),
            sc.get("runAsNonRoot"), sc.get("allowPrivilegeEscalation"),
            tuple(sorted(caps.get("add") or [])),
            tuple(sorted(caps.get("drop") or [])),
            sc.get("readOnlyRootFilesystem"),
            _seccomp_tuple(sc))


def pod_security_tuple(pod_spec_obj):
    """Pod-level securityContext fields crossed live vs rendered."""
    sc = pod_spec_obj.get("securityContext") or {}
    return (sc.get("runAsUser"), sc.get("runAsGroup"),
            sc.get("runAsNonRoot"), sc.get("fsGroup"),
            _seccomp_tuple(sc))


def container_env_tuples(container):
    """Normalized env + envFrom references of one container."""
    envs = []
    for env in container.get("env") or []:
        value_from = env.get("valueFrom") or {}
        refs = tuple(sorted(
            (kind, repr(sorted((ref or {}).items())))
            for kind in ("secretKeyRef", "configMapRef", "fieldRef",
                         "resourceFieldRef")
            for ref in [value_from.get(kind)] if ref))
        envs.append((env.get("name") or "", env.get("value"), refs))
    env_froms = []
    for entry in container.get("envFrom") or []:
        env_froms.append((
            entry.get("prefix") or "",
            (entry.get("secretRef") or {}).get("name"),
            (entry.get("configMapRef") or {}).get("name")))
    return (tuple(envs), tuple(env_froms))


def _live_drift(rendered_pod_spec, live_pod_spec):
    """First live-vs-render drift in security posture fields.

    Crosses pod-level securityContext (runAsUser/runAsGroup/
    runAsNonRoot/fsGroup/seccompProfile), per container/init/
    ephemeral by name: the set of containers, privilege-relevant
    securityContext fields incl. per-container seccompProfile, env
    and envFrom references; plus pod-level imagePullSecrets.
    Returns (code, detail) or ("", "") when clean. A clean render
    deployed with privileged=true, a secret envFrom, pod
    runAsUser=0 or seccomp Unconfined live must deny here even
    though the render itself is clean.
    """
    if pod_security_tuple(live_pod_spec) != \
            pod_security_tuple(rendered_pod_spec):
        return ("deployment-live-pod-security-context-mismatch",
                f"live pod securityContext "
                f"{pod_security_tuple(live_pod_spec)} != rendered "
                f"{pod_security_tuple(rendered_pod_spec)}")
    for list_key in ("containers", "initContainers",
                     "ephemeralContainers"):
        rendered_map = {c.get("name"): c
                        for c in rendered_pod_spec.get(list_key) or []}
        live_map = {c.get("name"): c
                    for c in live_pod_spec.get(list_key) or []}
        if set(rendered_map) != set(live_map):
            return ("deployment-live-containers-mismatch",
                    f"live {list_key} names {sorted(live_map)} != "
                    f"rendered {sorted(rendered_map)}")
        for name in sorted(rendered_map):
            if container_security_tuple(live_map[name]) != \
                    container_security_tuple(rendered_map[name]):
                return ("deployment-live-security-context-mismatch",
                        f"live {list_key[:-1]} {name!r} securityContext "
                        f"{container_security_tuple(live_map[name])} != "
                        f"rendered "
                        f"{container_security_tuple(rendered_map[name])}")
            if container_env_tuples(live_map[name]) != \
                    container_env_tuples(rendered_map[name]):
                return ("deployment-live-env-mismatch",
                        f"live {list_key[:-1]} {name!r} env/envFrom "
                        f"{container_env_tuples(live_map[name])} != "
                        f"rendered "
                        f"{container_env_tuples(rendered_map[name])}")
    def pull_names(spec_obj):
        return sorted((p or {}).get("name") or ""
                      for p in spec_obj.get("imagePullSecrets") or [])
    if pull_names(live_pod_spec) != pull_names(rendered_pod_spec):
        return ("deployment-live-imagepullsecrets-mismatch",
                f"live imagePullSecrets {pull_names(live_pod_spec)} != "
                f"rendered {pull_names(rendered_pod_spec)}")
    return "", ""


def norm_np_rule_list(value):
    return value or []


def _parse_iso8601(value):
    """Parse an ISO-8601 timestamp (trailing Z allowed); None on error."""
    import datetime as _dt
    if not isinstance(value, str) or not value.strip():
        return None
    text = value.strip()
    if text.endswith(("Z", "z")):
        text = text[:-1] + "+00:00"
    try:
        return _dt.datetime.fromisoformat(text)
    except ValueError:
        return None


def validate_enforcement_evidence(probe, namespace):
    """Bound-schema validation for NetworkPolicy traffic evidence.

    Returns a list of rejection reasons (empty = schema valid).
    Required: result, namespace (must equal the gate namespace),
    context/cluster, target (ip and/or pod) + port, source pod with
    outsideSelector=true, attempts, timeoutSecondsPerAttempt,
    startedAt and finishedAt (ISO-8601, finished >= started).
    A bare {"result": "denied"} is rejected: every field is named.
    """
    errors = []
    if not isinstance(probe, dict):
        return ["evidence is not a JSON object"]
    result = probe.get("result") or probe.get("probe")
    if result not in ("denied", "allowed"):
        errors.append(f"result={result!r} is not denied|allowed")
    ev_ns = probe.get("namespace")
    if not ev_ns:
        errors.append("namespace missing (evidence must bind the "
                      "probe to a namespace)")
    elif namespace and ev_ns != namespace:
        errors.append(f"namespace {ev_ns!r} != gate namespace "
                      f"{namespace!r}")
    if not (probe.get("context") or probe.get("cluster")):
        errors.append("context/cluster missing (evidence must bind "
                      "the probe to a kube context/cluster)")
    target = probe.get("target") or {}
    if not isinstance(target, dict) or not (
            target.get("ip") or target.get("pod")):
        errors.append("target missing ip/pod (evidence must name the "
                      "denied destination)")
    port = probe.get("port")
    if port is None and isinstance(target, dict):
        port = target.get("port")
    if not isinstance(port, int) or isinstance(port, bool) \
            or not (1 <= port <= 65535):
        errors.append(f"port={port!r} missing or not an int in "
                      "[1,65535]")
    source = probe.get("source") or {}
    if not isinstance(source, dict) or not source.get("pod"):
        errors.append("source.pod missing (evidence must name the "
                      "probe origin pod)")
    if not isinstance(source, dict) \
            or source.get("outsideSelector") is not True:
        errors.append("source.outsideSelector must be true (the "
                      "probe origin must sit outside the selected "
                      "pods)")
    attempts = probe.get("attempts")
    if not isinstance(attempts, int) or isinstance(attempts, bool) \
            or attempts < 1:
        errors.append(f"attempts={attempts!r} missing or not a "
                      "positive int")
    timeout_s = probe.get("timeoutSecondsPerAttempt")
    if not isinstance(timeout_s, (int, float)) \
            or isinstance(timeout_s, bool) or timeout_s <= 0:
        errors.append(f"timeoutSecondsPerAttempt={timeout_s!r} "
                      "missing or not a positive number")
    started = _parse_iso8601(probe.get("startedAt"))
    finished = _parse_iso8601(probe.get("finishedAt"))
    if started is None:
        errors.append(f"startedAt={probe.get('startedAt')!r} missing "
                      "or not ISO-8601")
    if finished is None:
        errors.append(f"finishedAt={probe.get('finishedAt')!r} "
                      "missing or not ISO-8601")
    if started is not None and finished is not None \
            and finished < started:
        errors.append("finishedAt is before startedAt")
    return errors


def np_specs_equal(rendered_spec, live_spec):
    """Structural equality of two NetworkPolicy specs (render vs live)."""
    if (rendered_spec.get("podSelector") or {}) != \
            (live_spec.get("podSelector") or {}):
        return False
    if set(rendered_spec.get("policyTypes") or []) != \
            set(live_spec.get("policyTypes") or []):
        return False
    if norm_np_rule_list(rendered_spec.get("ingress")) != \
            norm_np_rule_list(live_spec.get("ingress")):
        return False
    if norm_np_rule_list(rendered_spec.get("egress")) != \
            norm_np_rule_list(live_spec.get("egress")):
        return False
    return True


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

    lab_mode = bool(opts.get("lab_mode"))
    if lab_mode:
        checks.append(check_result(
            "lab-mode-explicit", "NOT_RUN", "lab-mode-explicit",
            "explicit --lab-mode: expected pins may be skipped, but "
            "the promotion is recorded as laboratory mode in the "
            "verdict (labMode=true) and --strict denies it"))

    # 1. Image pinned by the expected digest. In normal mode the
    # expected repository/digest are mandatory (HDB-337 #1); only
    # explicit lab mode may skip them (recorded above, NOT_RUN).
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
    elif not lab_mode and not expected_repo:
        checks.append(check_result(
            "image-digest", "FAIL", "expected-image-repository-missing",
            "normal mode requires --expected-image-repository "
            "(or explicit --lab-mode); the image is not verified "
            "against any expected repository"))
    elif not lab_mode and not expected_digest:
        checks.append(check_result(
            "image-digest", "FAIL", "expected-image-digest-missing",
            "normal mode requires --expected-image-digest "
            "(or explicit --lab-mode); the rendered digest is not "
            "verified against any expected value"))
    elif not lab_mode and not DIGEST_RE.match(expected_digest):
        checks.append(check_result(
            "image-digest", "FAIL", "expected-image-digest-malformed",
            f"expected image digest {expected_digest!r} is not "
            "sha256:<64 hex>"))
    elif expected_digest and digest != expected_digest:
        checks.append(check_result(
            "image-digest", "FAIL", "digest-mismatch",
            f"rendered digest {digest} != expected {expected_digest}"))
    elif expected_repo and repo != expected_repo:
        checks.append(check_result(
            "image-digest", "FAIL", "repository-mismatch",
            f"rendered repository {repo!r} != expected "
            f"{expected_repo!r}"))
    elif lab_mode and (not expected_repo or not expected_digest):
        checks.append(check_result(
            "image-digest", "NOT_RUN", "lab-mode-image-pin-skipped",
            f"lab mode: image {image} is digest-pinned in form but "
            "not verified against expected repository/digest"))
    else:
        checks.append(check_result(
            "image-digest", "PASS", "",
            f"image={image} matches the expected repository and digest"))

    # 2. OCI chart digest pin. In normal mode the observed digest
    # must be derived by the gate from the registry
    # (opts chart_digest_derived, CLI --chart-manifest-url); a
    # caller-supplied --observed-chart-digest is never trusted
    # outside lab mode (HDB-337 #1/#3).
    exp_chart = opts.get("expected_chart_digest") or ""
    derived_chart = opts.get("chart_digest_derived") or ""
    caller_chart = opts.get("observed_chart_digest") or ""
    chart_source = opts.get("chart_digest_source") or (
        "registry" if derived_chart else ("caller" if caller_chart else ""))
    obs_chart = derived_chart or (caller_chart if lab_mode else "")
    if exp_chart and not DIGEST_RE.match(exp_chart):
        checks.append(check_result(
            "chart-digest", "FAIL", "chart-digest-malformed",
            f"expected chart digest {exp_chart!r} is not sha256:<64 hex>"))
    elif not lab_mode and not exp_chart:
        checks.append(check_result(
            "chart-digest", "FAIL", "expected-chart-digest-missing",
            "normal mode requires --expected-chart-digest "
            "(or explicit --lab-mode); the chart artifact identity "
            "is not gated without it"))
    elif not lab_mode and not derived_chart:
        checks.append(check_result(
            "chart-digest", "FAIL", "chart-digest-not-derived",
            "normal mode requires the gate to derive the observed "
            "chart digest from the registry (--chart-manifest-url); "
            "a caller-supplied --observed-chart-digest is not "
            "trusted (it may equal the expected variable)"))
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
            f"OCI chart digest {obs_chart} matches the expected pin "
            f"(source={chart_source or 'registry'})"))
    else:
        checks.append(check_result(
            "chart-digest", "NOT_RUN", "chart-digest-not-checked",
            "lab mode without an expected chart digest; the chart "
            "artifact identity was not gated"))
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

    def lookup_role(binding):
        ref = binding.get("roleRef") or {}
        role = roles.get((ref.get("kind"), meta(binding).get("namespace"),
                          ref.get("name")))
        if role is None and ref.get("kind") == "ClusterRole":
            role = roles.get(("ClusterRole", "", ref.get("name")))
        return role

    def privileged_reason(binding):
        """'' when the bound role is not privileged, else a reason."""
        ref = binding.get("roleRef") or {}
        if ref.get("name") == "cluster-admin":
            return "cluster-admin"
        role = lookup_role(binding)
        for rule in (role or {}).get("rules") or []:
            why = rule_is_broad(rule)
            if why:
                return why
        return ""

    broad_code, broad_detail = "", ""
    bindings = ([(b, True) for b in find_kind(rendered, "RoleBinding")
                 + find_kind(rendered, "ClusterRoleBinding")]
                + [(b, False) for b in items_of(snapshot, "rolebindings")
                   + items_of(snapshot, "clusterrolebindings")])
    for binding, _is_rendered in bindings:
        subjects = binding.get("subjects") or []
        group_subjects = [s for s in subjects if s.get("kind") == "Group"]
        user_subjects = [s for s in subjects if s.get("kind") == "User"]
        ref = binding.get("roleRef") or {}
        bname = meta(binding).get("name")
        why = privileged_reason(binding)
        # Group/User subjects bound to a privileged role deny exactly
        # like the app ServiceAccount (HDB-337 #2). Narrow roles pass.
        # Exception: exact platform bootstrap tuples only (kind +
        # name + roleRef + complete subject set, live
        # ClusterRoleBindings). Any deviation denies -- a platform
        # NAME alone exempts nothing (names repeat across kinds and
        # namespaces, and subjects/roleRefs can be added).
        is_bootstrap = is_platform_bootstrap_binding(binding,
                                                     _is_rendered)
        if why and group_subjects and not is_bootstrap:
            gname = group_subjects[0].get("name")
            broad_code = "broad-credentials-group-binding"
            broad_detail = (
                f"{binding.get('kind')} {bname} binds Group {gname!r} "
                f"to privileged role {ref.get('kind')}/{ref.get('name')} "
                f"({why}); a group binding is as broad as a "
                "ServiceAccount binding")
            break
        if why and user_subjects and not is_bootstrap:
            uname = user_subjects[0].get("name")
            broad_code = "broad-credentials-user-binding"
            broad_detail = (
                f"{binding.get('kind')} {bname} binds User {uname!r} "
                f"to privileged role {ref.get('kind')}/{ref.get('name')} "
                f"({why})")
            break
        if not binds_app_sa(binding):
            continue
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
        role = lookup_role(binding)
        for rule in (role or {}).get("rules") or []:
            why_rule = rule_is_broad(rule)
            if why_rule:
                broad_code = f"broad-credentials-{why_rule}"
                broad_detail = (
                    f"{binding.get('kind')} {bname} grants a {why_rule} "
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

    # 5. No privileged container posture (app, init and ephemeral).
    all_entries = all_container_entries(pod_spec)
    priv_code, priv_detail = "", ""
    for entry_kind, container in all_entries:
        sc = container.get("securityContext") or {}
        pod_sc = pod_spec.get("securityContext") or {}
        run_as = sc.get("runAsUser", pod_sc.get("runAsUser"))
        label = f"{entry_kind} {container.get('name')}"
        if sc.get("privileged") is True:
            priv_code = "privileged-container"
            priv_detail = f"{label} is privileged"
        elif run_as == 0:
            priv_code = "privileged-container"
            priv_detail = f"{label} runs as uid 0"
        elif sc.get("allowPrivilegeEscalation") is not False:
            priv_code = "privilege-escalation-allowed"
            priv_detail = (
                f"{label} does not set "
                "allowPrivilegeEscalation=false")
        elif (sc.get("capabilities") or {}).get("add"):
            priv_code = "privileged-container"
            priv_detail = (
                f"{label} adds capabilities "
                f"{sc['capabilities']['add']}")
        if priv_code:
            break
    if priv_code:
        checks.append(check_result("pod-not-privileged", "FAIL",
                                   priv_code, priv_detail))
    else:
        checks.append(check_result(
            "pod-not-privileged", "PASS", "",
            "no privileged container/init/ephemeral, no uid 0, "
            "privilege escalation disabled and no added capabilities"))

    # 5b. No host namespaces, in the render or in the live Deployment.
    live_deployments_raw = (items_of(snapshot, "deployments")
                            if snapshot is not None else [])

    def find_live_deployment():
        if not deployments:
            return None
        want_name = meta(deployment).get("name")
        want_ns = meta(deployment).get("namespace") or namespace
        for candidate in live_deployments_raw:
            if meta(candidate).get("name") != want_name:
                continue
            cand_ns = meta(candidate).get("namespace")
            if cand_ns and want_ns and cand_ns != want_ns:
                continue
            return candidate
        return None

    live_deployment = find_live_deployment()
    host_code, host_detail = "", ""
    host_specs = [("rendered pod spec", pod_spec)]
    if live_deployment is not None:
        live_pod_spec = ((((live_deployment.get("spec") or {})
                            .get("template") or {}).get("spec") or {}))
        host_specs.append(("live Deployment pod spec", live_pod_spec))
    for source_label, spec_obj in host_specs:
        for flag in ("hostNetwork", "hostPID", "hostIPC"):
            if spec_obj.get(flag) is True:
                host_code = "host-namespaces-shared"
                host_detail = (
                    f"{source_label} sets {flag}=true; host namespaces "
                    "break pod isolation and never promote")
                break
        if host_code:
            break
    if host_code:
        checks.append(check_result("no-host-namespaces", "FAIL",
                                   host_code, host_detail))
    else:
        checks.append(check_result(
            "no-host-namespaces", "PASS", "",
            "hostNetwork/hostPID/hostIPC are not true in the rendered "
            "or live pod spec"))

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
        for _entry_kind, container in all_entries:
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
            for env_from in container.get("envFrom") or []:
                sref = (env_from.get("secretRef") or {})
                if sref.get("name") and sref["name"] not in allowed_secrets:
                    sec_code = "unexpected-secret-envfrom"
                    sec_detail = (
                        f"envFrom.secretRef {sref['name']!r} on "
                        f"{_entry_kind} {container.get('name')!r} is not "
                        f"in the allowed set {sorted(allowed_secrets)}; "
                        "the private profile imports no Secret env")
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

    # 6b. Live Deployment cross-checked against the rendered one
    # (HDB-337 #3): image by digest, replicas, volumes, ServiceAccount.
    dep_code, dep_detail = "", ""
    if not deployments:
        dep_code = "deployment-live-missing"
        dep_detail = "no rendered Deployment to cross-check live"
    elif snapshot is None:
        dep_code = "deployment-live-not-verified"
        dep_detail = "no cluster snapshot supplied; the live Deployment " \
            "cannot be verified against the render"
    elif live_deployment is None:
        dep_code = "deployment-live-missing"
        dep_detail = (
            f"no live Deployment named {meta(deployment).get('name')!r} "
            f"in namespace {namespace!r} in the snapshot")
    else:
        rendered_replicas = (deployment.get("spec") or {}).get("replicas", 1)
        live_replicas = (live_deployment.get("spec") or {}).get("replicas", 1)
        live_pod_spec_cross = ((((live_deployment.get("spec") or {})
                                   .get("template") or {}).get("spec") or {}))
        live_containers = live_pod_spec_cross.get("containers") or []
        live_app = next(
            (c for c in live_containers if c.get("name") == "hodei-boards"),
            live_containers[0] if live_containers else {})
        if rendered_replicas != 1:
            dep_code = "deployment-replicas-not-single-writer"
            dep_detail = (
                f"rendered replicas={rendered_replicas}; the private "
                "profile is single-writer (replicas must be 1)")
        elif live_replicas != rendered_replicas:
            dep_code = "deployment-live-replicas-mismatch"
            dep_detail = (
                f"live replicas={live_replicas} != rendered "
                f"replicas={rendered_replicas} (expected {rendered_replicas})")
        elif (live_app.get("image") or "") != image:
            dep_code = "deployment-live-image-mismatch"
            dep_detail = (
                f"live image {live_app.get('image')!r} != rendered "
                f"image {image!r}")
        elif volume_claim_map(live_pod_spec_cross) != \
                volume_claim_map(pod_spec):
            dep_code = "deployment-live-volumes-mismatch"
            dep_detail = (
                f"live volumes {volume_claim_map(live_pod_spec_cross)} "
                f"!= rendered volumes {volume_claim_map(pod_spec)}")
        elif (live_pod_spec_cross.get("serviceAccountName") or "") != app_sa:
            dep_code = "deployment-live-sa-mismatch"
            dep_detail = (
                f"live serviceAccountName "
                f"{live_pod_spec_cross.get('serviceAccountName')!r} != "
                f"rendered {app_sa!r}")
        elif _live_drift(pod_spec, live_pod_spec_cross)[0]:
            dep_code, dep_detail = _live_drift(pod_spec,
                                               live_pod_spec_cross)
    if dep_code:
        checks.append(check_result("deployment-live-matches-render",
                                   "FAIL", dep_code, dep_detail))
    else:
        checks.append(check_result(
            "deployment-live-matches-render", "PASS", "",
            f"live Deployment {meta(deployment).get('name')!r} matches "
            "the render (image by digest, replicas="
            f"{(deployment.get('spec') or {}).get('replicas', 1)}, volumes, "
            "ServiceAccount)"))

    # 6c. No NodePort exposure in rendered or live Services (HDB-337).
    def service_is_nodeport(svc_obj):
        svc_spec = svc_obj.get("spec") or {}
        if svc_spec.get("type") == "NodePort":
            return True
        return any(port.get("nodePort") is not None
                   for port in svc_spec.get("ports") or [])

    # No annotation can justify NodePort: annotations are authored
    # by the same render that exposes the service, so a reason
    # string ("x" padded to any length) would be self-attestation
    # by the party being gated. The private profile is
    # ClusterIP-only; EVERY NodePort denies (goldfish dictamen).
    svc_code, svc_detail = "", ""
    if snapshot is not None and "services" not in snapshot:
        svc_code = "service-snapshot-missing"
        svc_detail = ("cluster snapshot carries no 'services' collection "
                      "(regenerate it with gather_snapshot.py); a live "
                      "NodePort cannot be ruled out")
    rendered_services = find_kind(rendered, "Service")
    for svc_obj in rendered_services:
        if service_is_nodeport(svc_obj):
            svc_code = "service-nodeport-exposed"
            svc_detail = (
                f"rendered Service {meta(svc_obj).get('name')!r} exposes "
                "NodePort; the private profile is ClusterIP-only and "
                "no annotation can justify NodePort "
                f"({NODEPORT_ALLOW_ANNOTATION} is not honored)")
            break
    if not svc_code and snapshot is not None:
        for svc_obj in items_of(snapshot, "services"):
            if meta(svc_obj).get("namespace") not in (None, namespace) \
                    and namespace is not None:
                continue
            if not service_is_nodeport(svc_obj):
                continue
            svc_code = "service-nodeport-exposed"
            svc_detail = (
                f"live Service {meta(svc_obj).get('name')!r} exposes "
                "NodePort; the private profile is ClusterIP-only and "
                "no annotation can justify NodePort")
            break
    if svc_code:
        checks.append(check_result("no-nodeport-service", "FAIL",
                                   svc_code, svc_detail))
    else:
        checks.append(check_result(
            "no-nodeport-service", "PASS", "",
            "no rendered or live Service exposes NodePort (no "
            "annotation-based exception exists)"))

    # 7. NetworkPolicy applies to the app pods and denies both ways.
    rendered_np = find_kind(rendered, "NetworkPolicy")
    live_np = [n for n in items_of(snapshot, "networkpolicies")
               if not namespace or meta(n).get("namespace") in (None, namespace)]
    np_code, np_detail = "", ""
    for policy in rendered_np:
        spec = policy.get("spec") or {}
        rendered_match = selector_matches(spec.get("podSelector"), pod_labels)
        if rendered_match is None:
            np_code = "networkpolicy-rendered-selector-unverifiable"
            np_detail = (
                f"rendered NetworkPolicy {meta(policy).get('name')!r} "
                "selector uses matchExpressions the gate does not "
                "evaluate; denied fail-closed")
            break
        if not rendered_match:
            np_code = "networkpolicy-rendered-selector-mismatch"
            np_detail = (
                f"rendered NetworkPolicy {meta(policy).get('name')!r} "
                f"podSelector {spec.get('podSelector')} does not select "
                f"the app pods {pod_labels}")
            break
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
    if not np_code and snapshot is not None:
        # Rendered <-> live cross (HDB-337 #3): same name, same
        # selector and rules. A renamed or edited live policy that
        # still selects the pods structurally must not pass.
        live_by_name = {}
        for policy in live_np:
            live_by_name[(meta(policy).get("namespace"), meta(policy).get("name"))] = policy
            live_by_name[(None, meta(policy).get("name"))] = policy
        for policy in rendered_np:
            rname = meta(policy).get("name")
            rns = meta(policy).get("namespace") or namespace
            live_match = live_by_name.get((rns, rname)) \
                or live_by_name.get((None, rname))
            if live_match is None:
                np_code = "networkpolicy-live-differs-from-rendered"
                np_detail = (
                    f"rendered NetworkPolicy {rname!r} has no live "
                    "counterpart with the same name in the snapshot")
                break
            if not np_specs_equal(policy.get("spec") or {},
                                  live_match.get("spec") or {}):
                np_code = "networkpolicy-live-differs-from-rendered"
                np_detail = (
                    f"live NetworkPolicy {rname!r} spec "
                    f"{live_match.get('spec')} != rendered spec "
                    f"{policy.get('spec')}")
                break
    if np_code:
        checks.append(check_result("networkpolicy-applies-and-denies",
                                   "FAIL", np_code, np_detail))
    else:
        checks.append(check_result(
            "networkpolicy-applies-and-denies", "PASS", "",
            f"NetworkPolicy applies to the app pods in {namespace!r}, "
            "covers Ingress+Egress and denies both; render matches live"))

    # 8. NetworkPolicy enforcement evidence (HDB-337 #4, bound
    # schema per goldfish dictamen). PASS only with schema-complete
    # real-traffic denial evidence (validate_enforcement_evidence).
    # An observed ALLOWED result is a hard FAIL in every mode --
    # traffic the policy must deny reached its target, so the CNI
    # does not enforce here. Malformed/incomplete evidence FAILs
    # with named reasons (a bare {"result": "denied"} never passes).
    # No evidence at all stays NOT_RUN (--strict denies). The
    # evidence file is an operator attestation the gate cannot
    # verify cryptographically (declared trust limit).
    probe = opts.get("networkpolicy_enforcement")
    if probe is None and snapshot is not None:
        probe = snapshot.get("networkpolicyEnforcement")
    cni = str((snapshot or {}).get("cni") or "").lower()
    if probe is None:
        checks.append(check_result(
            "networkpolicy-enforcement", "NOT_RUN",
            "networkpolicy-enforcement-not-evidenced",
            f"no real-traffic denial evidence supplied (recorded CNI "
            f"name {cni or 'unknown'!r} is informational only; PASS "
            "by DaemonSet/CNI name was removed in HDB-337): "
            "structural policy verified, enforcement NOT_RUN"))
    else:
        probe_result = ""
        probe_detail = ""
        if isinstance(probe, dict):
            probe_result = str(probe.get("result")
                               or probe.get("probe") or "")
            probe_detail = str(probe.get("detail") or "")
        schema_errors = validate_enforcement_evidence(probe, namespace)
        if probe_result == "allowed":
            checks.append(check_result(
                "networkpolicy-enforcement", "FAIL",
                "networkpolicy-enforcement-allowed",
                "real-traffic probe was ALLOWED through: traffic the "
                "NetworkPolicy must deny reached its target, so the "
                f"CNI does not enforce here (recorded name "
                f"{cni or 'unknown'!r}); promotion denied in every "
                "mode" + (f"; schema also incomplete: "
                         f"{schema_errors}" if schema_errors else "")))
        elif probe_result != "denied":
            checks.append(check_result(
                "networkpolicy-enforcement", "FAIL",
                "networkpolicy-enforcement-evidence-malformed",
                f"enforcement evidence rejected: result="
                f"{probe_result!r} is not denied|allowed; "
                f"reasons={schema_errors}"))
        elif schema_errors:
            checks.append(check_result(
                "networkpolicy-enforcement", "FAIL",
                "networkpolicy-enforcement-evidence-malformed",
                "enforcement evidence rejected (bound schema "
                f"incomplete): reasons={schema_errors}; a bare "
                "result is not evidence"))
        else:
            checks.append(check_result(
                "networkpolicy-enforcement", "PASS", "",
                "schema-bound real-traffic probe denied: "
                f"namespace={probe.get('namespace')!r} target="
                f"{probe.get('target')} port="
                f"{probe.get('port') or (probe.get('target') or {}).get('port')} "
                f"attempts={probe.get('attempts')} "
                f"source={(probe.get('source') or {}).get('pod')!r} "
                f"outsideSelector=true"
                + (f"; {probe_detail}" if probe_detail else "")))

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
    elif lab_mode:
        # Distinct suffix so a verdict-only consumer comparing
        # verdict == "PROMOTE" can never mistake a lab promotion
        # for a real one (rc stays 0 in lab; see README warning).
        verdict = "PROMOTE-LAB"
    else:
        verdict = "PROMOTE"
    result = {
        "verdict": verdict,
        "strict": strict,
        "labMode": lab_mode,
        "namespace": namespace,
        "inputs": {
            "expectedImageRepository": expected_repo,
            "expectedImageDigest": expected_digest,
            "expectedChartDigest": exp_chart or None,
            "observedChartDigest": obs_chart or None,
            "chartDigestSource": chart_source or None,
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
    # Derive the observed chart digest from the registry itself in
    # normal mode; the caller variable is lab-mode only (HDB-337).
    derived_chart = ""
    chart_source = ""
    if args.chart_manifest_url:
        derived_chart = fetch_chart_digest_from_registry(args.chart_manifest_url)
        chart_source = "registry"
    elif args.lab_mode and args.observed_chart_digest:
        derived_chart = ""
        chart_source = "caller"
    enforcement = None
    if args.networkpolicy_enforcement_evidence:
        enforcement = load_json_object(
            args.networkpolicy_enforcement_evidence,
            "NetworkPolicy enforcement evidence")
    opts = {
        "namespace": args.namespace,
        "expected_image_repository": args.expected_image_repository,
        "expected_image_digest": args.expected_image_digest,
        "expected_chart_digest": args.expected_chart_digest,
        "observed_chart_digest": args.observed_chart_digest,
        "chart_digest_derived": derived_chart,
        "chart_digest_source": chart_source,
        "networkpolicy_enforcement": enforcement,
        "allowed_secret_names": args.allowed_secret_name or [],
        "strict": args.strict,
        "lab_mode": args.lab_mode,
    }
    result, _ctx = evaluate(rendered, snapshot, evidence, opts)
    text = json.dumps(result, indent=2, sort_keys=True) + "\n"
    if args.output:
        Path(args.output).write_text(text, encoding="utf-8")
    sys.stdout.write(text)
    return 0 if result["verdict"].startswith("PROMOTE") else 1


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
    check.add_argument("--observed-chart-digest",
                       help="lab mode only: caller-supplied observed "
                            "chart digest (normal mode derives it "
                            "from --chart-manifest-url instead)")
    check.add_argument("--chart-manifest-url",
                       help="OCI registry manifest URL; the gate "
                            "GETs the manifest and derives the "
                            "observed chart digest from its BODY "
                            "(SHA-256 of served bytes; the "
                            "Docker-Content-Digest header, if sent, "
                            "must match; no header-only fallback)")
    check.add_argument("--networkpolicy-enforcement-evidence",
                       help="JSON file with bound-schema real-traffic "
                            "probe evidence (namespace, context, "
                            "target, port, source.outsideSelector, "
                            "attempts, timeout, startedAt/finishedAt); "
                            "a bare result is rejected, allowed FAILs")
    check.add_argument("--lab-mode", action="store_true",
                       help="explicit laboratory mode: expected pins "
                            "may be skipped, recorded in the verdict; "
                            "never use for a real promotion")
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
