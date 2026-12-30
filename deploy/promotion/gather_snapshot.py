#!/usr/bin/env python3
"""Gather the cluster snapshot and storage evidence for the gate.

Runs read-only ``kubectl get -o json`` calls and writes one JSON
snapshot consumed by ``check_promotion.py``. Secret objects are
recorded by name and type only: values are never read, requested or
written. Storage evidence is derived from the observed cluster: the
StorageClass and provisioner of the target claim, every Bound claim
in the namespace, and whether the provisioner is a CSI driver
present in the snapshot. Services are collected (HDB-337) so the
gate can deny a live NodePort exposure; the CNI name is recorded
for information only and never yields an enforcement PASS.

Usage::

  python3 deploy/promotion/gather_snapshot.py \\
    --namespace <ns> --claim <pvc-name> \\
    --out /tmp/snapshot.json --csi-evidence-out /tmp/csi-evidence.json \\
    [--context <kube-context>] [--kubeconfig <path>]

Exit 0: both files written. Exit 1: a kubectl call failed (nothing
is silently omitted; the failing call is named on stderr).
"""

import argparse
import json
import subprocess
import sys


class GatherError(Exception):
    pass


def run_get(argv_prefix, args):
    argv = list(argv_prefix) + args
    proc = subprocess.run(argv, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, text=True, timeout=300)
    if proc.returncode != 0:
        raise GatherError(
            f"{' '.join(argv)} failed rc={proc.returncode}: "
            f"{proc.stderr.strip()[-300:]}")
    return proc.stdout


def get_json(prefix, args):
    out = run_get(prefix, [*args, "-o", "json"])
    try:
        data = json.loads(out)
    except json.JSONDecodeError as exc:
        raise GatherError(f"{' '.join(args)}: invalid JSON: {exc}") from exc
    if isinstance(data, dict) and isinstance(data.get("items"), list):
        return data["items"]
    return data


def get_items(prefix, args):
    data = get_json(prefix, args)
    if isinstance(data, list):
        return data
    if isinstance(data, dict):
        return [data]
    raise GatherError(f"{' '.join(args)}: unexpected shape")


def strip_object(obj):
    meta = obj.get("metadata") or {}
    meta.pop("managedFields", None)
    annotations = meta.get("annotations") or {}
    annotations.pop("kubectl.kubernetes.io/last-applied-configuration", None)
    if annotations:
        meta["annotations"] = annotations
    else:
        meta.pop("annotations", None)
    return obj


def strip_all(items):
    return [strip_object(dict(item)) for item in items]


def detect_cni(prefix, namespace):
    for ds, label in (("kindnet", "kindnetd"), ("cilium", "cilium"),
                      ("calico-node", "calico"), ("canal", "canal")):
        proc = subprocess.run(
            [*prefix, "get", "daemonset", ds, "-n", "kube-system",
             "--ignore-not-found=true", "-o", "name"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            timeout=120)
        if proc.returncode == 0 and proc.stdout.strip():
            return label
    return "unknown"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--namespace", required=True)
    parser.add_argument("--claim", required=True,
                        help="target PVC evidencing the single-writer volume")
    parser.add_argument("--out", required=True)
    parser.add_argument("--csi-evidence-out", required=True)
    parser.add_argument("--context")
    parser.add_argument("--kubeconfig")
    args = parser.parse_args(argv)

    prefix = ["kubectl"]
    if args.context:
        prefix += ["--context", args.context]
    if args.kubeconfig:
        prefix += ["--kubeconfig", args.kubeconfig]
    ns = args.namespace
    try:
        snapshot = {
            "namespace": ns,
            "cni": detect_cni(prefix, ns),
            "networkpolicies": strip_all(get_items(
                prefix, ["get", "networkpolicies", "-n", ns])),
            "roles": strip_all(get_items(prefix, ["get", "roles", "-n", ns])),
            "clusterroles": strip_all(get_items(
                prefix, ["get", "clusterroles"])),
            "rolebindings": strip_all(get_items(
                prefix, ["get", "rolebindings", "-n", ns])),
            "clusterrolebindings": strip_all(get_items(
                prefix, ["get", "clusterrolebindings"])),
            "serviceaccounts": strip_all(get_items(
                prefix, ["get", "serviceaccounts", "-n", ns])),
            "deployments": strip_all(get_items(
                prefix, ["get", "deployments", "-n", ns])),
            "services": strip_all(get_items(
                prefix, ["get", "services", "-n", ns])),
            "storageclasses": strip_all(get_items(
                prefix, ["get", "storageclasses"])),
            "csidrivers": strip_all(get_items(prefix, ["get", "csidrivers"])),
            "pvcs": strip_all(get_items(
                prefix, ["get", "persistentvolumeclaims", "-n", ns])),
            # Names and types only: Secret values are never requested.
            "secrets": [
                {"metadata": {"name": (s.get("metadata") or {}).get("name"),
                              "namespace": ns},
                 "type": s.get("type")}
                for s in get_items(prefix, ["get", "secrets", "-n", ns])
            ],
        }
        claim = get_json(prefix, ["get", "pvc", args.claim, "-n", ns])
        if not isinstance(claim, dict):
            raise GatherError(f"claim {args.claim!r} in {ns!r} not found")
    except GatherError as exc:
        print(f"gather failed: {exc}", file=sys.stderr)
        return 1

    claim_spec = claim.get("spec") or {}
    sc_name = claim_spec.get("storageClassName") or ""
    storageclasses = {((s.get("metadata") or {}).get("name")): s
                      for s in snapshot["storageclasses"]}
    live_sc = storageclasses.get(sc_name) or {}
    provisioner = live_sc.get("provisioner") or ""
    driver_names = {((d.get("metadata") or {}).get("name"))
                    for d in snapshot["csidrivers"]}
    is_csi = bool(provisioner) and provisioner in driver_names
    bound = []
    for pvc in snapshot["pvcs"]:
        status = pvc.get("status") or {}
        spec = pvc.get("spec") or {}
        if status.get("phase") != "Bound":
            continue
        bound.append({
            "namespace": ns,
            "name": (pvc.get("metadata") or {}).get("name"),
            "phase": "Bound",
            "storageClassName": spec.get("storageClassName"),
            "accessModes": spec.get("accessModes") or [],
            "volumeName": spec.get("volumeName"),
        })
    evidence = {
        "storageClass": sc_name,
        "provisioner": provisioner,
        "provisionerKind": "csi" if is_csi else "non-csi-provisioner",
        "csidriver": provisioner if is_csi else None,
        "claim": args.claim,
        "pvcs": bound,
    }
    with open(args.out, "w", encoding="utf-8") as handle:
        handle.write(json.dumps(snapshot, indent=2, sort_keys=True) + "\n")
    with open(args.csi_evidence_out, "w", encoding="utf-8") as handle:
        handle.write(json.dumps(evidence, indent=2, sort_keys=True) + "\n")
    print(json.dumps({
        "snapshot": args.out,
        "csiEvidence": args.csi_evidence_out,
        "namespace": ns,
        "cni": snapshot["cni"],
        "storageClass": sc_name,
        "provisioner": provisioner,
        "provisionerKind": evidence["provisionerKind"],
        "boundPvcs": len(bound),
        "services": len(snapshot["services"]),
        "secretsListedByNameOnly": len(snapshot["secrets"]),
    }, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
