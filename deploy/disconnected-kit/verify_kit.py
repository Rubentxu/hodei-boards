#!/usr/bin/env python3
"""Offline verification of a disconnected Hodei Boards kit (HDB-306).

Fail-closed, stdlib plus a local ``cosign`` binary; no network is
needed or used (the caller may run it under a dead proxy or in a
``--network=none`` container, as the HDB-306 exercise does):

1. Trust root: with ``--expected-fingerprint <sha256>`` the kit
   public key must hash to that externally supplied fingerprint
   (from the delivery receipt or another out-of-band channel),
   checked BEFORE the kit's own pin. Without it, the key must
   hash to the fingerprint pinned in the kit's ``trust-root.json``
   and declared in the kit manifest -- internal consistency only:
   a kit whose whole root (key pair, pin and manifest) was
   substituted passes every internal check, so trust requires
   the external anchor. A different root aborts first either way.
2. Kit manifest signature: ``cosign verify-blob`` over
   ``kit-manifest.json`` against that key, Rekor/timestamp
   thresholds at 0 (offline local-key mode, same contract as
   ``scripts/verify_provenance.py``). A tampered manifest or a
   bundle from another key fails here.
3. Every file listed in the manifest exists with the declared
   size and SHA-256; every file present is listed (the manifest
   and its bundle are the only unlisted files). A missing piece
   and an altered byte both fail, with distinct reasons.
4. Signed pieces: for each entry of ``pieces.signed``, the
   provenance bundle verifies against the kit key and the
   artifact file hashes to the digest declared in the signed
   provenance -- i.e. ``scripts/verify_provenance.py`` semantics
   reimplemented inline so the kit verifies standalone.
5. OCI layout: ``oci-layout/index.json`` carries each declared
   manifest digest, and every blob the manifests reference
   (config and layers) is present under ``blobs/sha256/``.
6. SBOM: the kit SBOM hashes to the manifest digest, parses as
   JSON, declares ``spdxVersion`` SPDX-2.3 and a non-empty package
   list. That is a digest-bound SPDX-2.3-subset check, not a full
   SBOM validation.
7. Catalog metadata: ``catalog-metadata.json`` agrees with the
   manifest on every digest and exact version, declares the
   private and team profiles plus a support section, and does
   not claim a ``latest`` reference anywhere (checked over the
   manifest and catalog texts too).

Exit codes: 0 verified, 1 verification failure
(``HDB306-KIT-FAIL reason=... check=...``), 2 tool/usage error.
With ``--json-out`` a machine report {checks, result} is written
even on failure (tool errors exit 2 without a report).
"""

import argparse
import hashlib
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

SCHEMA = "hodei-boards-disconnected-kit/1"
SHA256_HEX = re.compile(r"^[0-9a-f]{64}$")
DIGEST_RE = re.compile(r"^sha256:([0-9a-f]{64})$")
UNLISTED_OK = {"kit-manifest.json", "kit-manifest.json.bundle.json"}


class KitFail(Exception):
    def __init__(self, reason, detail, check):
        super().__init__(detail)
        self.reason = reason
        self.detail = detail
        self.check = check


class ToolFail(Exception):
    pass


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def tail(text, limit=300):
    flat = " ".join((text or "").split())
    return flat[-limit:] if len(flat) > limit else flat


def load_json(path, reason, what, check):
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise KitFail(reason, f"cannot read {what}: {exc}", check) from exc


class Verifier:
    def __init__(self, kit, cosign, expected_fingerprint=None):
        self.kit = Path(kit)
        self.cosign = cosign
        self.expected_fingerprint = expected_fingerprint
        self.checks = []
        self.manifest = None
        self.fingerprint = None

    def ok(self, check_id, detail):
        self.checks.append({"id": check_id, "status": "PASS",
                            "detail": detail})
        print(f"PASS {check_id}: {detail}", flush=True)

    def fail(self, reason, detail, check_id):
        raise KitFail(reason, detail, check_id)

    # -- cosign -----------------------------------------------------------

    def cosign_verify_blob(self, signed_file, bundle, check_id):
        pubkey = self.kit / "trust-root.pub"
        proc = subprocess.run(
            [self.cosign, "verify-blob", "--key", str(pubkey),
             "--bundle", str(bundle),
             "--rekor-threshold=0", "--timestamp-threshold=0",
             str(signed_file)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, timeout=180, check=False)
        if proc.returncode != 0:
            self.fail(
                "signature-invalid",
                f"cosign verify-blob rejected {signed_file.name} "
                f"(rc={proc.returncode}): {tail(proc.stderr or proc.stdout)}",
                check_id)

    # -- steps --------------------------------------------------------------

    def step_trust_root(self):
        check = "trust_root"
        pubkey = self.kit / "trust-root.pub"
        if not pubkey.is_file():
            self.fail("piece-missing", "trust-root.pub absent from kit",
                      check)
        self.fingerprint = sha256_file(pubkey)
        # External anchor first (goldfish HDB-306): when the
        # operator supplies the expected fingerprint out-of-band,
        # it is compared before the kit's own pin is even read.
        if self.expected_fingerprint is not None:
            if not SHA256_HEX.match(self.expected_fingerprint):
                self.fail("external-fingerprint-invalid",
                          "--expected-fingerprint is not SHA-256 hex",
                          check)
            if self.fingerprint != self.expected_fingerprint:
                self.fail("external-fingerprint-mismatch",
                          f"kit public key fingerprints to "
                          f"{self.fingerprint[:12]}... but the "
                          f"externally supplied fingerprint is "
                          f"{self.expected_fingerprint[:12]}...; the "
                          "kit root is not the anchored root",
                          check)
        pin = load_json(self.kit / "trust-root.json", "pin-unreadable",
                        "trust-root pin", check)
        expected = pin.get("public_key_sha256") or ""
        if not SHA256_HEX.match(expected):
            self.fail("pin-invalid", "pin public_key_sha256 is not "
                    "SHA-256 hex", check)
        if self.fingerprint != expected:
            self.fail("root-fingerprint-mismatch",
                      f"kit public key fingerprints to "
                      f"{self.fingerprint[:12]}... but the pin says "
                      f"{expected[:12]}...", check)
        manifest_root = ((self.manifest or {}).get("trustRoot") or {})
        if manifest_root.get("public_key_sha256") != expected:
            self.fail("root-fingerprint-mismatch",
                      "kit manifest declares a different trust root "
                      "than the pin", check)
        if manifest_root.get("issuer") != pin.get("issuer"):
            self.fail("root-issuer-mismatch",
                      "kit manifest issuer != pin issuer", check)
        anchor = "external" if self.expected_fingerprint \
            else "internal-only"
        self.ok(check, f"fingerprint={self.fingerprint[:12]}... "
                       f"issuer={pin.get('issuer')!r} anchor={anchor}")

    def step_manifest_signature(self):
        check = "manifest_signature"
        bundle = self.kit / "kit-manifest.json.bundle.json"
        if not bundle.is_file():
            self.fail("signature-missing",
                      "kit-manifest.json.bundle.json absent", check)
        self.cosign_verify_blob(self.kit / "kit-manifest.json",
                                bundle, check)
        self.ok(check, "cosign verify-blob over kit-manifest.json "
                       "against the kit key (offline thresholds 0)")

    def step_files(self):
        check = "file_digests"
        listed = {}
        for entry in self.manifest.get("files") or []:
            rel = entry.get("path") or ""
            listed[rel] = entry
            target = self.kit / rel
            if not target.is_file():
                self.fail("piece-missing",
                          f"manifest lists {rel} but it is absent "
                          "from the kit", check)
            if target.stat().st_size != entry.get("size_bytes"):
                self.fail("digest-mismatch",
                          f"{rel}: size {target.stat().st_size} != "
                          f"declared {entry.get('size_bytes')}", check)
            actual = sha256_file(target)
            if actual != entry.get("sha256"):
                self.fail("digest-mismatch",
                          f"{rel}: hashes to {actual[:12]}... but the "
                          f"signed manifest declares "
                          f"{str(entry.get('sha256'))[:12]}...", check)
        present = set()
        for path in self.kit.rglob("*"):
            if path.is_file():
                present.add(path.relative_to(self.kit).as_posix())
        unlisted = sorted(present - set(listed) - UNLISTED_OK)
        if unlisted:
            self.fail("unlisted-file",
                      f"files present but not in the signed manifest: "
                      f"{unlisted[:5]}", check)
        self.ok(check, f"{len(listed)} listed files hash to the "
                       "signed manifest; no unlisted files")

    def step_signed_pieces(self):
        check = "signed_pieces"
        pieces = ((self.manifest.get("pieces") or {}).get("signed")
                  or {})
        if not pieces:
            self.fail("provenance-invalid",
                      "manifest declares no signed pieces", check)
        for name in sorted(pieces):
            entry = pieces[name]
            prov_rel = entry.get("provenance") or ""
            prov_path = self.kit / prov_rel
            if not prov_path.is_file():
                self.fail("piece-missing",
                          f"provenance {prov_rel} absent", check)
            bundle = self.kit / (prov_rel + ".bundle.json")
            if not bundle.is_file():
                self.fail("signature-missing",
                          f"provenance bundle for {name} absent", check)
            self.cosign_verify_blob(prov_path, bundle, check)
            prov = load_json(prov_path, "provenance-unreadable",
                             f"provenance of {name}", check)
            issuer = prov.get("issuer") or {}
            if issuer.get("public_key_sha256") != self.fingerprint:
                self.fail("issuer-root-mismatch",
                          f"provenance of {name} was not issued under "
                          "the kit trust root", check)
            artifact = prov.get("artifact") or {}
            artifact_path = self.kit / (entry.get("file") or "")
            if not artifact_path.is_file():
                self.fail("piece-missing",
                          f"signed artifact {entry.get('file')} absent",
                          check)
            if sha256_file(artifact_path) != artifact.get("sha256"):
                self.fail("artifact-digest-mismatch",
                          f"{entry.get('file')} does not hash to the "
                          f"digest declared in its signed provenance "
                          f"({name})", check)
        self.ok(check, f"{len(pieces)} signed provenances verify "
                       "against the kit key and their artifacts hash "
                       "to the declared digests")

    def step_oci_layout(self):
        check = "oci_layout"
        layout = self.kit / "oci-layout"
        index = load_json(layout / "index.json", "layout-unreadable",
                          "OCI layout index", check)
        by_digest = {}
        for desc in index.get("manifests") or []:
            by_digest[desc.get("digest")] = desc
        declared = ((self.manifest.get("pieces") or {}).get("oci")
                    or {})
        if not declared:
            self.fail("layout-invalid", "manifest declares no OCI "
                      "pieces", check)
        blobs_checked = 0
        for name in sorted(declared):
            piece = declared[name]
            digest = piece.get("manifest_digest") or ""
            if digest not in by_digest:
                self.fail("layout-digest-missing",
                          f"{name}: manifest {digest} not in layout "
                          "index", check)
            match = DIGEST_RE.match(digest)
            blob = layout / "blobs" / "sha256" / match.group(1)
            manifest = load_json(blob, "layout-unreadable",
                                 f"manifest blob of {name}", check)
            refs = [manifest.get("config") or {}]
            refs += manifest.get("layers") or []
            for ref in refs:
                sub = DIGEST_RE.match(ref.get("digest") or "")
                if not sub:
                    self.fail("layout-invalid",
                              f"{name}: bad blob digest "
                              f"{ref.get('digest')!r}", check)
                target = (layout / "blobs" / "sha256" / sub.group(1))
                if not target.is_file():
                    self.fail("piece-missing",
                              f"{name}: blob {ref.get('digest')} "
                              "absent from the layout", check)
                blobs_checked += 1
        self.ok(check, f"{len(declared)} OCI manifests in the index; "
                       f"{blobs_checked} referenced blobs present")

    def step_sbom(self):
        check = "sbom"
        sbom_info = self.manifest.get("sbom") or {}
        rel = sbom_info.get("file") or "sbom.spdx.json"
        path = self.kit / rel
        if not path.is_file():
            self.fail("piece-missing", f"SBOM {rel} absent", check)
        if sha256_file(path) != sbom_info.get("sha256"):
            self.fail("sbom-digest-mismatch",
                      "SBOM does not hash to the manifest digest",
                      check)
        doc = load_json(path, "sbom-unreadable", "SBOM", check)
        packages = doc.get("packages") or []
        if doc.get("spdxVersion") != "SPDX-2.3" or not packages:
            self.fail("sbom-invalid", "SBOM is not an SPDX-2.3 document "
                      "with packages", check)
        self.ok(check, f"SPDX-2.3 subset check, {len(packages)} "
                       "package entries, digest-bound to the manifest")

    def step_catalog(self):
        check = "catalog_metadata"
        catalog = load_json(self.kit / "catalog-metadata.json",
                            "catalog-unreadable", "catalog metadata",
                            check)
        pieces = self.manifest.get("pieces") or {}
        oci = pieces.get("oci") or {}
        signed = pieces.get("signed") or {}
        pairs = [
            ("app image digest",
             (catalog.get("artifacts") or {}).get("appImage"),
             oci.get("app")),
            ("chart digest",
             (catalog.get("artifacts") or {}).get("chart"),
             oci.get("chart")),
            ("maintenance digest",
             (catalog.get("artifacts") or {}).get("maintenanceImage"),
             oci.get("maintenance")),
        ]
        for label, cat_piece, man_piece in pairs:
            if (cat_piece or {}).get("manifest_digest") != \
                    (man_piece or {}).get("manifest_digest"):
                self.fail("catalog-digest-mismatch",
                          f"catalog {label} != kit manifest", check)
        for label, key in (("CLI", "cli"), ("SDK", "sdk"),
                           ("chart tarball", "chartTarball")):
            cat_piece = (catalog.get("artifacts") or {}).get(key) or {}
            man_piece = signed.get(key) or {}
            if cat_piece.get("sha256") != man_piece.get("sha256"):
                self.fail("catalog-digest-mismatch",
                          f"catalog {label} sha256 != signed piece "
                          "sha256 in kit manifest", check)
        if (catalog.get("artifacts") or {}).get("sbom", {}).get(
                "sha256") != (self.manifest.get("sbom") or {}).get(
                    "sha256"):
            self.fail("catalog-digest-mismatch",
                      "catalog SBOM sha256 != kit manifest", check)
        profiles = {p.get("id") for p in catalog.get("profiles") or []}
        if not {"private", "team"} <= profiles:
            self.fail("catalog-profile-missing",
                      f"catalog profiles {sorted(profiles)} do not "
                      "declare private+team", check)
        support = catalog.get("support") or {}
        if not support.get("document") or not support.get("scope"):
            self.fail("catalog-support-missing",
                      "catalog support section is incomplete", check)
        version = catalog.get("version") or {}
        if version.get("chart") != (pieces.get("chartVersion")):
            self.fail("catalog-version-mismatch",
                      "catalog chart version != manifest", check)
        self.ok(check, f"catalog digests/versions match the signed "
                       f"manifest; profiles={sorted(profiles)}; "
                       f"support={support.get('document')}")

    def step_no_latest(self):
        check = "no_latest"
        texts = []
        for rel in ("kit-manifest.json", "catalog-metadata.json"):
            texts.append((self.kit / rel).read_text(
                encoding="utf-8", errors="replace"))
        joined = "\n".join(texts)
        if ":latest" in joined:
            self.fail("latest-reference",
                      "a ':latest' reference appears in the kit "
                      "manifest or catalog metadata", check)
        self.ok(check, "no ':latest' in kit manifest or catalog "
                       "metadata; every piece is digest-addressed")

    def run(self):
        manifest_path = self.kit / "kit-manifest.json"
        if not manifest_path.is_file():
            self.fail("piece-missing", "kit-manifest.json absent",
                      "manifest")
        self.manifest = load_json(manifest_path, "manifest-unreadable",
                                  "kit manifest", "manifest")
        if self.manifest.get("schema") != SCHEMA:
            self.fail("manifest-invalid",
                      f"unexpected schema "
                      f"{self.manifest.get('schema')!r}", "manifest")
        self.checks.append({"id": "manifest", "status": "PASS",
                            "detail": f"schema={SCHEMA} "
                                      f"product={self.manifest.get('product')} "
                                      f"version={self.manifest.get('version')}"})
        print(f"PASS manifest: schema={SCHEMA}", flush=True)
        self.step_trust_root()
        self.step_manifest_signature()
        self.step_files()
        self.step_signed_pieces()
        self.step_oci_layout()
        self.step_sbom()
        self.step_catalog()
        self.step_no_latest()
        return {"checks": self.checks, "result": "PASS"}


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__.splitlines()[0])
    parser.add_argument("--kit", required=True, help="kit directory")
    parser.add_argument("--expected-fingerprint", default=None,
                        help="SHA-256 hex fingerprint of the kit "
                             "public key, supplied out-of-band "
                             "(delivery receipt); compared before "
                             "the kit pin. Without it only internal "
                             "consistency is checked")
    parser.add_argument("--cosign", default=None,
                        help="cosign binary (default: PATH lookup)")
    parser.add_argument("--json-out", default=None,
                        help="write a {checks,result} JSON report")
    args = parser.parse_args(argv)
    cosign = args.cosign or shutil.which("cosign")
    if not cosign:
        print("HDB306-KIT-TOOL-FAIL detail=cosign not found on PATH",
              file=sys.stderr)
        return 2
    verifier = Verifier(args.kit, cosign,
                        expected_fingerprint=args.expected_fingerprint)
    try:
        report = verifier.run()
    except KitFail as exc:
        report = {"checks": verifier.checks + [
            {"id": exc.check, "status": "FAIL",
             "detail": f"reason={exc.reason} {exc.detail}"}],
            "result": "FAIL", "reason": exc.reason,
            "failedCheck": exc.check}
        if args.json_out:
            Path(args.json_out).write_text(
                json.dumps(report, indent=2, sort_keys=True) + "\n",
                encoding="utf-8")
        print(f"HDB306-KIT-FAIL reason={exc.reason} "
              f"check={exc.check} detail={exc.detail}",
              file=sys.stderr)
        return 1
    if args.json_out:
        Path(args.json_out).write_text(
            json.dumps(report, indent=2, sort_keys=True) + "\n",
            encoding="utf-8")
    print(f"HDB306-KIT-PASS kit={args.kit} "
          f"checks={len(report['checks'])} offline=local-key-verify")
    return 0


if __name__ == "__main__":
    sys.exit(main())

