#!/usr/bin/env python3
"""License graph control for HDB-278 (lock <-> graphs <-> texts).

Crosses Cargo.lock with the cargo metadata resolve graph per
destination (feature set) and target, and checks every component in
the crossed graphs for: a valid SPDX license expression, a recorded
OR election, a covering license text at the package root, and a
provenance record. Vendor patches ([patch.crates-io] path entries)
must additionally be attributable to the registry original in the
local cargo cache.

Scope (explicit, see compat/evidence/hdb-278/README.md):
- Target: x86_64-unknown-linux-gnu (host) only. The unfiltered graph
  does not resolve offline (etcetera 0.8.0 is not in the cache), so
  lock packages reachable only on other targets are inventoried as
  omitted-other-target, never passed silently.
- Destinations: feature sets of the hodei-boards binary package:
  default, hosted-postgres, fabric-wire, all-features.
- Edge kinds: normal (shipped), build, dev are all crossed. A
  missing SPDX/text/provenance in any crossed graph blocks.

OR election rule: left-first. An OR node elects its left branch;
AND requires both branches; WITH attaches the exception to the
leaf. The election is recorded per component in the inventory.

Legacy slash expressions ("MIT/Apache-2.0", "Apache-2.0 / MIT")
normalize to OR before parsing, matching their crates.io meaning.

Text coverage is filename-based at the package root (LICENSE*,
COPYING; COPYRIGHT is a notice and never covers). A required leaf
is covered by a filename containing its token (MIT, APACHE,
UNICODE, BOOST for BSL-1.0, BSD, UNLICENSE, ZLIB) or by consuming
one generic license file. Workspace members are covered by the
repository-root LICENSE when their expression equals
[workspace.package] license. This checks presence and provenance,
not legal equivalence of the text contents.

A leaf with no root text may be covered by an attributed external
text stored in the repo (default compat/evidence/hdb-278/texts/,
override with --texts-dir). The registry file provenance.json must
record, per text: crate, exact lock version, elected SPDX leaf,
repo-relative file, sha256 of the file bytes, and a complete source
(local-checkout with repo/commit/path, or url with url/ref). The
control validates the record, the version against Cargo.lock and
the sha256; an incomplete or mismatched record still blocks. A
text is never borrowed from another component's package root.

Vendor attribution: the vendored src/ tree must equal the registry
src/ tree in the local cache after the single documented HDB-271
normalization (usize::max_value() -> usize::MAX in
fallible-iterator). Any other difference blocks as unattributed.

Exit codes: 0 = PASS, 1 = FAIL (blocking findings), 2 = tool or
configuration error (never a traceback).
"""

import argparse
import fnmatch
import hashlib
import json
import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path

HOST_TARGET = "x86_64-unknown-linux-gnu"
TEXTS_REL_DIR = "compat/evidence/hdb-278/texts"
PROVENANCE_FILE = "provenance.json"
BINARY_PACKAGE = "hodei-boards"
DESTINATIONS = [
    ("default", []),
    ("hosted-postgres", ["--features", "hosted-postgres"]),
    ("fabric-wire", ["--features", "fabric-wire"]),
    ("all-features", ["--all-features"]),
]
# Documented HDB-271 normalization applied to registry bytes before
# comparison with the vendored tree (single attributed adjustment).
VENDOR_NORMALIZATIONS = [
    (b"usize::max_value()", b"usize::MAX"),
]
TOKEN_FOR_LEAF = {
    "MIT": "MIT",
    "Apache-2.0": "APACHE",
    "Unicode-3.0": "UNICODE",
    "BSL-1.0": "BOOST",
    "BSD-2-Clause": "BSD",
    "BSD-3-Clause": "BSD",
    "Unlicense": "UNLICENSE",
    "Zlib": "ZLIB",
}


class ToolError(Exception):
    """Typed configuration/usage error (exit 2)."""


class SpdxError(ValueError):
    """Invalid SPDX expression."""


# --- SPDX parsing -------------------------------------------------

_TOKEN_RE = re.compile(r"\(|\)|[A-Za-z0-9_.:+][A-Za-z0-9_.:+/-]*")


def normalize_slashes(expr):
    """Legacy crates.io slash means OR; no license id contains '/'."""
    return re.sub(r"\s*/\s*", " OR ", expr.strip())


def tokenize_spdx(expr):
    tokens = []
    pos = 0
    text = normalize_slashes(expr)
    while pos < len(text):
        if text[pos].isspace():
            pos += 1
            continue
        m = _TOKEN_RE.match(text, pos)
        if not m:
            raise SpdxError("unexpected character %r in %r" % (text[pos], expr))
        tokens.append(m.group(0))
        pos = m.end()
    if not tokens:
        raise SpdxError("empty license expression")
    return tokens


class Parser:
    def __init__(self, tokens):
        self.tokens = tokens
        self.pos = 0

    def peek(self):
        return self.tokens[self.pos] if self.pos < len(self.tokens) else None

    def next(self):
        tok = self.peek()
        self.pos += 1
        return tok

    def parse(self):
        node = self.parse_or()
        if self.pos != len(self.tokens):
            raise SpdxError("trailing tokens: %r" % (self.tokens[self.pos:],))
        return node

    def parse_or(self):
        node = self.parse_and()
        while self.peek() == "OR":
            self.next()
            node = ("OR", node, self.parse_and())
        return node

    def parse_and(self):
        node = self.parse_with()
        while self.peek() == "AND":
            self.next()
            node = ("AND", node, self.parse_with())
        return node

    def parse_with(self):
        node = self.parse_primary()
        if self.peek() == "WITH":
            self.next()
            exc = self.next()
            if exc is None or exc in ("AND", "OR", "WITH", "(", ")"):
                raise SpdxError("WITH without exception id")
            if node[0] != "LIC":
                raise SpdxError("WITH applies to a single license id")
            node = ("WITH", node, exc)
        return node

    def parse_primary(self):
        tok = self.next()
        if tok is None:
            raise SpdxError("unexpected end of expression")
        if tok == "(":
            node = self.parse_or()
            if self.next() != ")":
                raise SpdxError("missing closing parenthesis")
            return node
        if tok in ("AND", "OR", "WITH", ")"):
            raise SpdxError("unexpected operator %r" % tok)
        if "/" in tok:
            raise SpdxError("un-normalized slash in token %r" % tok)
        return ("LIC", tok)


def parse_spdx(expr):
    if not isinstance(expr, str) or not expr.strip():
        raise SpdxError("license expression must be a non-empty string")
    return Parser(tokenize_spdx(expr)).parse()


def canonical(node):
    if node[0] == "LIC":
        return node[1]
    if node[0] == "WITH":
        return "%s WITH %s" % (canonical(node[1]), node[2])
    if node[0] == "AND":
        left = canonical(node[1])
        right = canonical(node[2])
        if node[1][0] == "OR":
            left = "(%s)" % left
        if node[2][0] == "OR":
            right = "(%s)" % right
        return "%s AND %s" % (left, right)
    return "%s OR %s" % (canonical(node[1]), canonical(node[2]))


def elect(node):
    """Left-first OR election. Returns [{license, exception}]."""
    if node[0] == "LIC":
        return [{"license": node[1], "exception": None}]
    if node[0] == "WITH":
        return [{"license": node[1][1], "exception": node[2]}]
    if node[0] == "OR":
        return elect(node[1])
    out = elect(node[1]) + elect(node[2])
    seen = []
    for item in out:
        if item not in seen:
            seen.append(item)
    return seen


def all_leaves(node):
    if node[0] == "LIC":
        return [node[1]]
    if node[0] == "WITH":
        return [node[1][1]]
    return all_leaves(node[1]) + all_leaves(node[2])


# --- Cargo inputs ---------------------------------------------------


def load_lock(repo_root):
    path = Path(repo_root) / "Cargo.lock"
    try:
        with open(path, "rb") as fh:
            data = tomllib.load(fh)
    except (OSError, tomllib.TOMLDecodeError) as exc:
        raise ToolError("cannot read %s: %s" % (path, exc))
    entries = {}
    for pkg in data.get("package", []):
        key = (pkg["name"], pkg["version"])
        if key in entries:
            raise ToolError("duplicate Cargo.lock entry for %s %s" % key)
        entries[key] = pkg
    return entries


def load_workspace_license(repo_root):
    path = Path(repo_root) / "Cargo.toml"
    try:
        with open(path, "rb") as fh:
            data = tomllib.load(fh)
    except (OSError, tomllib.TOMLDecodeError) as exc:
        raise ToolError("cannot read %s: %s" % (path, exc))
    return data.get("workspace", {}).get("package", {}).get("license")


def load_patch_table(repo_root):
    path = Path(repo_root) / "Cargo.toml"
    try:
        with open(path, "rb") as fh:
            data = tomllib.load(fh)
    except (OSError, tomllib.TOMLDecodeError) as exc:
        raise ToolError("cannot read %s: %s" % (path, exc))
    patches = []
    for name, spec in data.get("patch", {}).get("crates-io", {}).items():
        if isinstance(spec, dict) and "path" in spec:
            patches.append({"name": name, "path": spec["path"]})
    return patches


def run_metadata(repo_root, target, feature_args):
    cmd = [
        "cargo", "metadata", "--locked", "--offline",
        "--filter-platform", target, "--format-version", "1",
    ] + list(feature_args)
    try:
        proc = subprocess.run(
            cmd, cwd=str(repo_root), capture_output=True, text=True,
            timeout=300, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise ToolError("cannot run cargo metadata: %s" % exc)
    if proc.returncode != 0:
        tail = (proc.stderr or "").strip().splitlines()[-3:]
        raise ToolError(
            "cargo metadata %s failed for target %s: %s"
            % (" ".join(feature_args) or "(default)", target, " | ".join(tail))
        )
    try:
        return json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        raise ToolError("cargo metadata returned invalid JSON: %s" % exc)


def cargo_version():
    try:
        proc = subprocess.run(
            ["cargo", "--version"], capture_output=True, text=True,
            timeout=30, check=False,
        )
        return (proc.stdout or "").strip() or "unknown"
    except (OSError, subprocess.TimeoutExpired):
        return "unknown"


# Edge contexts: normal=0, build=1, dev=2. A dependency inherits
# max(source context, edge kind), so build/dev subtrees stay in
# their context and dev edges of normal packages become dev.
def edge_contexts(metadata, roots):
    nodes = {n["id"]: n for n in metadata.get("resolve", {}).get("nodes", [])}
    ctx = {}
    stack = []
    for root in roots:
        if root in nodes:
            ctx[root] = {0}
            stack.append(root)
    while stack:
        cur = stack.pop()
        for dep in nodes[cur].get("deps", []):
            tgt = dep["pkg"]
            for kind in dep.get("dep_kinds", []):
                ek = 0 if kind.get("kind") is None else (
                    1 if kind.get("kind") == "build" else 2)
                for c in list(ctx.get(cur, {0})):
                    nc = max(c, ek)
                    bag = ctx.setdefault(tgt, set())
                    if nc not in bag:
                        bag.add(nc)
                        stack.append(tgt)
    return ctx


def package_id(metadata, name):
    for pkg in metadata["packages"]:
        if pkg["name"] == name:
            return pkg["id"]
    return None


# --- License texts --------------------------------------------------

def root_license_files(manifest_dir):
    """Root license-ish file names (relative, LICENSES/ descended)."""
    out = []
    try:
        names = sorted(os.listdir(manifest_dir))
    except OSError:
        return out
    for name in names:
        upper = name.upper()
        full = Path(manifest_dir) / name
        if upper == "LICENSES" and full.is_dir():
            for child in sorted(os.listdir(full)):
                if (full / child).is_file():
                    out.append("LICENSES/" + child)
        elif full.is_file() and upper.startswith(
                ("LICENSE", "COPYING", "COPYRIGHT")):
            out.append(name)
    return out


def token_for(license_id):
    return TOKEN_FOR_LEAF.get(license_id, license_id.upper().replace("-", ""))


def cover_election(required, files):
    """Map each required leaf to a covering file, or None.

    Specific filename token first; otherwise consume one generic
    LICENSE*/COPYING file. COPYRIGHT never covers.
    """
    lic_files = [f for f in files
                 if f.upper().startswith(("LICENSE", "COPYING"))]
    known_tokens = set(TOKEN_FOR_LEAF.values())
    generic = [f for f in lic_files
               if not any(tok in f.rsplit("/", 1)[-1].upper()
                          for tok in known_tokens)]
    used = set()
    covering = {}
    for item in required:
        token = token_for(item["license"])
        hit = None
        for f in lic_files:
            base = f.rsplit("/", 1)[-1].upper()
            if token in base and f not in used:
                hit = f
                break
        if hit is None:
            for f in generic:
                if f not in used:
                    hit = f
                    break
        if hit is not None:
            used.add(hit)
        covering[item["license"]] = hit
    return covering


def exception_covered(item, covering_file, files):
    if not item.get("exception"):
        return True
    token = item["exception"].upper().split("-")[0]
    if any(token in f.rsplit("/", 1)[-1].upper() for f in files):
        return True
    # Generic covering file (e.g. LICENSE.txt) is taken to carry the
    # exception text; filename-level heuristic, recorded as such.
    if covering_file is not None:
        base = covering_file.rsplit("/", 1)[-1].upper()
        generic = base.startswith(("LICENSE", "COPYING")) and all(
            token_for(leaf) not in base
            for leaf in TOKEN_FOR_LEAF
        )
        return generic
    return False


# --- Vendor attribution ---------------------------------------------

def cargo_home():
    return Path(os.environ.get("CARGO_HOME") or (Path.home() / ".cargo"))


def registry_src_dir(name, version):
    base = cargo_home() / "registry" / "src"
    matches = sorted(base.glob("*/%s-%s" % (name, version)))
    return matches[0] if matches else None


def read_manifest_license(manifest_path):
    try:
        with open(manifest_path, "rb") as fh:
            data = tomllib.load(fh)
    except (OSError, tomllib.TOMLDecodeError):
        return None, None
    pkg = data.get("package", {})
    return pkg.get("name"), pkg.get("license")


def tree_files(root):
    out = {}
    root = Path(root)
    if not root.is_dir():
        return out
    for path in sorted(root.rglob("*")):
        if path.is_file():
            out[str(path.relative_to(root))] = path
    return out


def normalized_bytes(data):
    for old, new in VENDOR_NORMALIZATIONS:
        data = data.replace(old, new)
    return data


def compare_vendor_trees(vendor_dir, registry_dir):
    """Returns (status, differing_paths). Status in
    identical|normalized-only|differ."""
    vfiles = tree_files(Path(vendor_dir) / "src")
    rfiles = tree_files(Path(registry_dir) / "src")
    differ = []
    for rel in sorted(set(vfiles) | set(rfiles)):
        if rel not in vfiles or rel not in rfiles:
            differ.append(rel)
            continue
        if normalized_bytes(vfiles[rel].read_bytes()) != \
                normalized_bytes(rfiles[rel].read_bytes()):
            differ.append(rel)
    if differ:
        return "differ", differ
    raw_differ = [
        rel for rel in vfiles
        if vfiles[rel].read_bytes() != rfiles[rel].read_bytes()
    ]
    return ("normalized-only" if raw_differ else "identical"), []


def read_manifest_fields(manifest_path):
    try:
        with open(manifest_path, "rb") as fh:
            data = tomllib.load(fh)
    except (OSError, tomllib.TOMLDecodeError):
        return {}
    return data.get("package", {})


def check_vendors(repo_root, patches, cache_lookup=None):
    lookup = cache_lookup or registry_src_dir
    records = []
    findings = []
    for patch in patches:
        vendor_dir = Path(repo_root) / patch["path"]
        fields = read_manifest_fields(vendor_dir / "Cargo.toml")
        orig_fields = read_manifest_fields(vendor_dir / "Cargo.toml.orig")
        name = fields.get("name") or patch["name"]
        version = fields.get("version")
        record = {
            "name": name, "path": patch["path"], "version": version,
            "license": fields.get("license"),
            "license_orig": orig_fields.get("license"),
            "status": "unknown",
        }
        if fields.get("license") != orig_fields.get("license"):
            findings.append({
                "component": name, "category": "vendor-license-mismatch",
                "detail": "vendor license %r != Cargo.toml.orig license %r"
                          % (fields.get("license"),
                             orig_fields.get("license")),
            })
        reg_dir = lookup(name, version) if version else None
        record["registry_dir"] = str(reg_dir) if reg_dir else None
        if reg_dir is None:
            findings.append({
                "component": name, "category": "vendor-unattributed",
                "detail": "registry original %s-%s not found in local cache"
                          % (name, version),
            })
        else:
            status, differ = compare_vendor_trees(vendor_dir, reg_dir)
            record["status"] = status
            record["differing_paths"] = differ
            if status == "differ":
                findings.append({
                    "component": name, "category": "vendor-unattributed",
                    "detail": "src differs from registry original: %s"
                              % ", ".join(differ),
                })
        records.append(record)
    return records, findings


# --- Attributed external texts ---------------------------------------

def load_external_registry(texts_dir):
    """Index provenance.json entries by (crate, version, license).

    Returns (index, global_errors). A missing registry is not an
    error (no external texts); a malformed one blocks globally.
    """
    index = {}
    errors = []
    if texts_dir is None:
        return index, errors
    path = Path(texts_dir) / PROVENANCE_FILE
    if not path.is_file():
        return index, errors
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return index, ["provenance.json unreadable: %s" % exc]
    entries = data.get("texts") if isinstance(data, dict) else None
    if data.get("version") != 1 or not isinstance(entries, list):
        return index, ["provenance.json schema version must be 1 with "
                       "a texts list"]
    for entry in entries:
        if not isinstance(entry, dict):
            errors.append("provenance entry is not an object: %r" % (entry,))
            continue
        key = (entry.get("crate"), entry.get("version"),
               entry.get("license"))
        index.setdefault(key, []).append(entry)
    return index, errors


def validate_external_entry(entry, texts_dir, crate, version, license_id):
    """Returns (ok, reason). Validates one registry record fully."""
    if entry.get("crate") != crate:
        return False, "crate %r != %r" % (entry.get("crate"), crate)
    if entry.get("version") != version:
        return False, "version %r != lock version %r" % (
            entry.get("version"), version)
    if entry.get("license") != license_id:
        return False, "license %r != elected leaf %r" % (
            entry.get("license"), license_id)
    sha = entry.get("sha256")
    if not (isinstance(sha, str) and re.fullmatch(r"[0-9a-f]{64}", sha)):
        return False, "sha256 missing or malformed"
    rel = entry.get("file")
    if not isinstance(rel, str) or not rel or Path(rel).is_absolute() \
            or ".." in Path(rel).parts:
        return False, "file %r is not a safe relative path" % (rel,)
    source = entry.get("source")
    if not isinstance(source, dict):
        return False, "source missing"
    kind = source.get("kind")
    if kind == "local-checkout":
        for field in ("repo", "commit", "path"):
            if not str(source.get(field) or "").strip():
                return False, "source.%s missing" % field
    elif kind == "url":
        for field in ("url", "ref"):
            if not str(source.get(field) or "").strip():
                return False, "source.%s missing" % field
    else:
        return False, "source.kind %r unsupported" % (kind,)
    target = Path(texts_dir) / rel
    if not target.is_file():
        return False, "text file %s not found" % rel
    digest = hashlib.sha256(target.read_bytes()).hexdigest()
    if digest != sha:
        return False, "sha256 mismatch for %s" % rel
    return True, ""


# --- Inventory ------------------------------------------------------

def context_labels(ctx_set):
    labels = []
    if 0 in ctx_set:
        labels.append("normal")
    if 1 in ctx_set:
        labels.append("build")
    if 2 in ctx_set:
        labels.append("dev")
    return labels


def build_inventory(repo_root, lock, meta_by_dest, target,
                    workspace_license, patches, vendor_records,
                    vendor_findings, external_index=None,
                    texts_dir=None, external_errors=None):
    repo_root = Path(repo_root)
    all_meta = meta_by_dest["all-features"]
    by_id = {p["id"]: p for p in all_meta["packages"]}
    key_of = {}
    for pid, pkg in by_id.items():
        key_of[pid] = (pkg["name"], pkg["version"])
    members = set(all_meta.get("workspace_members", []))
    binary_id = package_id(all_meta, BINARY_PACKAGE)
    # Per-destination shipped (normal-context) membership.
    dest_normal = {}
    for dest, meta in meta_by_dest.items():
        roots = [x for x in [package_id(meta, BINARY_PACKAGE)] if x]
        ctx = edge_contexts(meta, roots)
        keys = set()
        idmap = {p["id"]: (p["name"], p["version"]) for p in meta["packages"]}
        for pid, bag in ctx.items():
            if 0 in bag and pid in idmap:
                keys.add(idmap[pid])
        dest_normal[dest] = keys
    # Workspace-wide contexts under all-features.
    ws_ctx = edge_contexts(all_meta, list(members))
    vendor_by_name = {r["name"]: r for r in vendor_records}
    root_license = repo_root / "LICENSE"
    findings = list(vendor_findings)
    for detail in external_errors or []:
        findings.append({
            "component": "(external registry)",
            "category": "external-registry-invalid",
            "detail": detail,
        })
    components = []
    for pkg in sorted(all_meta["packages"],
                      key=lambda p: (p["name"], p["version"])):
        key = (pkg["name"], pkg["version"])
        lock_entry = lock.get(key)
        destinations = sorted(d for d, keys in dest_normal.items()
                              if key in keys)
        ctx_set = ws_ctx.get(pkg["id"], set())
        if destinations:
            category = "shipped"
        elif ctx_set == {1}:
            category = "build-only"
        elif 2 in ctx_set:
            category = "dev-only"
        else:
            category = "unreached"
            findings.append({
                "component": pkg["name"], "category": "unreached-graph",
                "detail": "in all-features resolve but unreachable from "
                          "workspace roots",
            })
        reasons = []
        if lock_entry is None:
            reasons.append("unknown-not-in-lock")
            findings.append({
                "component": pkg["name"], "category": "unknown-not-in-lock",
                "detail": "graph component %s %s absent from Cargo.lock"
                          % key,
            })
        manifest_dir = str(Path(pkg["manifest_path"]).parent)
        files = root_license_files(manifest_dir)
        is_member = pkg["id"] in members
        raw = pkg.get("license")
        parsed = None
        normalized = None
        election = []
        if pkg.get("license_file"):
            election = [{"license": None, "exception": None,
                         "covering_file": pkg["license_file"],
                         "covering_kind": "root",
                         "external_file": None, "external_sha256": None,
                         "external_source": None,
                         "exception_covered": True}]
            if pkg["license_file"] not in files:
                reasons.append("missing-text")
        elif not raw:
            reasons.append("missing-spdx")
            findings.append({
                "component": pkg["name"], "category": "missing-spdx",
                "detail": "no license expression and no license_file",
            })
        else:
            try:
                parsed = parse_spdx(raw)
                normalized = canonical(parsed)
            except SpdxError as exc:
                reasons.append("invalid-spdx")
                findings.append({
                    "component": pkg["name"], "category": "invalid-spdx",
                    "detail": str(exc),
                })
        covering = {}
        if parsed is not None:
            required = elect(parsed)
            effective = list(files)
            root_covered = (
                is_member and workspace_license is not None
                and raw.strip() == workspace_license.strip()
                and root_license.is_file()
            )
            if root_covered and "LICENSE" not in effective:
                effective = ["LICENSE"] + effective
            covering = cover_election(required, effective)
            external_notes = []
            for item in required:
                hit = covering.get(item["license"])
                ext_entry = None
                if hit is None and external_index is not None \
                        and texts_dir is not None:
                    key = (pkg["name"], pkg["version"], item["license"])
                    candidates = external_index.get(key, [])
                    if len(candidates) == 1:
                        ok, why = validate_external_entry(
                            candidates[0], texts_dir, pkg["name"],
                            pkg["version"], item["license"])
                        if ok:
                            ext_entry = candidates[0]
                            hit = "external:" + ext_entry["file"]
                        else:
                            external_notes.append(
                                "%s: %s" % (item["license"], why))
                    elif len(candidates) > 1:
                        external_notes.append(
                            "%s: ambiguous external registry entries"
                            % item["license"])
                exc_ok = exception_covered(
                    item, hit, effective) if ext_entry is None else True
                election.append({
                    "license": item["license"],
                    "exception": item["exception"],
                    "covering_file": hit,
                    "covering_kind": ("external" if ext_entry is not None
                                       else ("root" if hit else None)),
                    "external_file": (ext_entry or {}).get("file"),
                    "external_sha256": (ext_entry or {}).get("sha256"),
                    "external_source": (ext_entry or {}).get("source"),
                    "exception_covered": exc_ok,
                })
                if hit is None:
                    if "missing-text" not in reasons:
                        reasons.append("missing-text")
                elif not exc_ok:
                    reasons.append("missing-exception-text")
            if reasons and parsed is not None and \
                    "missing-text" in reasons:
                missing = [e["license"] for e in election
                           if e["covering_file"] is None]
                detail = ("no covering root text for %s "
                          "(root files: %s)" % (", ".join(missing),
                                                 ", ".join(files) or "none"))
                if external_notes:
                    detail += "; external registry: " + "; ".join(
                        external_notes)
                findings.append({
                    "component": pkg["name"], "category": "missing-text",
                    "detail": detail,
                })
        for reason in reasons:
            if reason.startswith("missing-exception"):
                findings.append({
                    "component": pkg["name"],
                    "category": "missing-exception-text",
                    "detail": "exception text not covered for %s"
                              % ", ".join(e["license"] for e in election),
                })
        if pkg["source"]:
            provenance = "registry %s" % pkg["source"]
            if lock_entry and lock_entry.get("checksum"):
                provenance += " checksum %s" % lock_entry["checksum"]
        elif pkg["name"] in vendor_by_name:
            vrec = vendor_by_name[pkg["name"]]
            provenance = (
                "vendor patch %s attributed=%s registry=%s"
                % (patch_path(patches, pkg["name"]), vrec["status"],
                   vrec.get("registry_dir"))
            )
        elif is_member:
            provenance = "workspace member; root LICENSE text"
        else:
            provenance = "path %s" % manifest_dir
        components.append({
            "name": pkg["name"], "version": pkg["version"],
            "category": category, "destinations": destinations,
            "contexts": context_labels(ctx_set),
            "source": pkg.get("source"),
            "checksum": (lock_entry or {}).get("checksum"),
            "spdx_raw": raw, "spdx_normalized": normalized,
            "license_file": pkg.get("license_file"),
            "all_leaves": all_leaves(parsed) if parsed else [],
            "election": election,
            "root_license_files": files,
            "manifest_dir": manifest_dir,
            "provenance": provenance,
            "status": "blocked" if reasons else "ok",
            "reasons": reasons,
        })
    host_keys = set(key_of.values())
    omitted = [{"name": n, "version": v}
               for (n, v) in sorted(lock.keys() - host_keys)]
    return {
        "target": target,
        "destinations": {d: sorted("%s %s" % k for k in keys)
                         for d, keys in sorted(dest_normal.items())},
        "components": components,
        "omitted_other_target": omitted,
        "vendor": vendor_records,
        "findings": findings,
    }


def patch_path(patches, name):
    for patch in patches:
        if patch["name"] == name:
            return patch["path"]
    return "?"


# --- Orchestration and report ---------------------------------------

def run_check(repo_root, target, texts_dir=None):
    repo_root = Path(repo_root)
    if texts_dir is None:
        texts_dir = repo_root / TEXTS_REL_DIR
    if not (repo_root / "Cargo.lock").is_file():
        raise ToolError("no Cargo.lock under %s" % repo_root)
    lock = load_lock(repo_root)
    workspace_license = load_workspace_license(repo_root)
    patches = load_patch_table(repo_root)
    meta_by_dest = {}
    for dest, args in DESTINATIONS:
        meta_by_dest[dest] = run_metadata(repo_root, target, args)
    vendor_records, vendor_findings = check_vendors(repo_root, patches)
    external_index, external_errors = load_external_registry(texts_dir)
    inventory = build_inventory(
        repo_root, lock, meta_by_dest, target, workspace_license,
        patches, vendor_records, vendor_findings,
        external_index=external_index, texts_dir=texts_dir,
        external_errors=external_errors,
    )
    inventory["external_texts"] = sorted(
        (entry for entries in external_index.values()
         for entry in entries),
        key=lambda e: (str(e.get("crate")), str(e.get("version")),
                       str(e.get("license"))))
    inventory["texts_dir"] = str(texts_dir)
    inventory["lock_total"] = len(lock)
    inventory["cargo_version"] = cargo_version()
    inventory["binary_package"] = BINARY_PACKAGE
    failed = bool(inventory["findings"]) or any(
        c["status"] != "ok" for c in inventory["components"])
    inventory["result"] = "FAIL" if failed else "PASS"
    return inventory


def render_report(inv):
    lines = []
    lines.append("license_control: target=%s cargo=%s result=%s"
                 % (inv["target"], inv["cargo_version"], inv["result"]))
    lines.append("lock packages: %d (host graph: %d, omitted-other-target: %d)"
                 % (inv["lock_total"], len(inv["components"]),
                    len(inv["omitted_other_target"])))
    for dest in sorted(inv["destinations"]):
        lines.append("destination %-16s shipped(normal): %d"
                     % (dest, len(inv["destinations"][dest])))
    cats = {}
    for comp in inv["components"]:
        cats[comp["category"]] = cats.get(comp["category"], 0) + 1
    lines.append("categories: %s" % ", ".join(
        "%s=%d" % (k, cats[k]) for k in sorted(cats)))
    for vrec in inv["vendor"]:
        lines.append("vendor %-28s %s license=%r registry=%s"
                     % (vrec["name"], vrec["status"], vrec["license"],
                        vrec.get("registry_dir")))
    lines.append("external attributed texts registered: %d"
                 % len(inv.get("external_texts", [])))
    blocked = [c for c in inv["components"] if c["status"] != "ok"]
    lines.append("blocked components: %d" % len(blocked))
    for comp in blocked:
        lines.append("  BLOCKED %s %s [%s] %s"
                     % (comp["name"], comp["version"], comp["category"],
                        ", ".join(comp["reasons"])))
    for finding in inv["findings"]:
        if finding["category"] == "missing-text":
            continue  # already listed per component above
        lines.append("  FINDING %s %s: %s" % (
            finding["component"], finding["category"], finding["detail"]))
    lines.append("AC1 (every shipped component has SPDX, OR election, "
                 "text, provenance): %s"
                 % ("FAIL" if any(c["category"] == "shipped"
                                  and c["status"] != "ok"
                                  for c in inv["components"]) else "PASS"))
    blocking = {"unknown-not-in-lock", "vendor-unattributed",
                "vendor-license-mismatch", "unreached-graph"}
    lines.append("AC2 (unknown component or unattributed vendor patch "
                 "blocks): %s"
                 % ("FAIL" if any(f["category"] in blocking
                                  for f in inv["findings"]) else "PASS"))
    return "\n".join(lines) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Cross Cargo.lock with per-destination graphs and "
                    "check SPDX, OR election, texts and provenance.")
    parser.add_argument("--repo-root", default=".",
                        help="repository root (default: current directory)")
    parser.add_argument("--target", default=HOST_TARGET,
                        help="cargo target triple (default: %(default)s)")
    parser.add_argument("--inventory-out",
                        help="write the JSON inventory to this path")
    parser.add_argument("--texts-dir", default=None,
                        help="attributed external texts directory "
                             "(default: <repo-root>/" + TEXTS_REL_DIR + ")")
    args = parser.parse_args(argv)
    try:
        inventory = run_check(args.repo_root, args.target,
                              texts_dir=args.texts_dir)
    except ToolError as exc:
        print("license_control: error: %s" % exc, file=sys.stderr)
        return 2
    if args.inventory_out:
        try:
            Path(args.inventory_out).write_text(
                json.dumps(inventory, indent=2, sort_keys=True) + "\n",
                encoding="utf-8")
        except OSError as exc:
            print("license_control: error: cannot write inventory: %s" % exc,
                  file=sys.stderr)
            return 2
    sys.stdout.write(render_report(inventory))
    return 0 if inventory["result"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
