#!/usr/bin/env python3
"""Unit tests for the HDB-278 license graph control.

Run with: python3 scripts/test_license_control.py

Fixtures are synthetic metadata/lock structures and temp package
directories: no cargo invocation and no network. Positive case: a
complete tree passes. Negative cases: a removed license text, an
unknown graph component absent from the lock, and an unattributed
vendor difference each produce blocking findings.
"""

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import license_control as lc


def write_files(root, files):
    root = Path(root)
    for rel, content in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")


def pkg(pid, name, version, license_expr, manifest_dir, source=None):
    return {
        "id": pid, "name": name, "version": version,
        "license": license_expr, "license_file": None,
        "source": source,
        "manifest_path": str(Path(manifest_dir) / "Cargo.toml"),
    }


def meta(packages, edges, members):
    nodes = []
    for p in packages:
        deps = []
        for tgt, kind in edges.get(p["id"], []):
            deps.append({"pkg": tgt, "dep_kinds": [
                {"kind": kind, "target": None}]})
        nodes.append({"id": p["id"], "deps": deps, "features": []})
    return {
        "packages": packages, "workspace_members": members,
        "resolve": {"nodes": nodes},
    }


class SpdxTests(unittest.TestCase):
    def test_or_election_left_first(self):
        ast = lc.parse_spdx("MIT OR Apache-2.0")
        self.assertEqual([e["license"] for e in lc.elect(ast)], ["MIT"])
        ast = lc.parse_spdx("Apache-2.0 OR BSL-1.0 OR MIT")
        self.assertEqual([e["license"] for e in lc.elect(ast)], ["Apache-2.0"])

    def test_legacy_slash_normalizes_to_or(self):
        ast = lc.parse_spdx("MIT/Apache-2.0")
        self.assertEqual(lc.canonical(ast), "MIT OR Apache-2.0")
        ast = lc.parse_spdx("Apache-2.0 / MIT")
        self.assertEqual(lc.canonical(ast), "Apache-2.0 OR MIT")

    def test_and_compound_requires_both(self):
        ast = lc.parse_spdx("(MIT OR Apache-2.0) AND Unicode-3.0")
        self.assertEqual([e["license"] for e in lc.elect(ast)],
                         ["MIT", "Unicode-3.0"])
        self.assertEqual(lc.canonical(ast),
                         "(MIT OR Apache-2.0) AND Unicode-3.0")

    def test_with_exception(self):
        ast = lc.parse_spdx(
            "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT")
        elected = lc.elect(ast)
        self.assertEqual(elected[0]["license"], "Apache-2.0")
        self.assertEqual(elected[0]["exception"], "LLVM-exception")

    def test_invalid_expressions(self):
        for bad in ["", "MIT OR", "(MIT", "MIT WITH", "OR MIT", "MIT AND"]:
            with self.assertRaises(lc.SpdxError, msg=bad):
                lc.parse_spdx(bad)


class InventoryTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        write_files(self.root, {"LICENSE": "MIT License\n"})

    def tearDown(self):
        self.tmp.cleanup()

    def build(self, extra_packages=(), extra_edges=None, lock_extra=None,
              dep_files=None, member_license="MIT",
              workspace_license="MIT"):
        crates = self.root / "crates"
        member_dir = crates / "hodei-boards-core"
        member_dir.mkdir(parents=True, exist_ok=True)
        bin_dir = crates / "hodei-boards"
        bin_dir.mkdir(parents=True, exist_ok=True)
        dep_dir = self.root / "registry" / "dep-1.0.0"
        files = dep_files if dep_files is not None else {
            "LICENSE-MIT": "MIT\n", "LICENSE-APACHE": "Apache\n"}
        write_files(dep_dir, files)
        packages = [
            pkg("id-bin", "hodei-boards", "0.1.0", "MIT", bin_dir),
            pkg("id-core", "hodei-boards-core", "0.1.0",
                member_license, member_dir),
            pkg("id-dep", "dep", "1.0.0", "MIT OR Apache-2.0", dep_dir,
                source="registry+https://github.com/rust-lang/crates.io-index"),
        ]
        packages.extend(extra_packages)
        edges = {
            "id-bin": [("id-core", None), ("id-dep", None)],
            "id-core": [("id-dep", None)],
        }
        if extra_edges:
            for src_id, targets in extra_edges.items():
                edges[src_id] = edges.get(src_id, []) + list(targets)
        m = meta(packages, edges, ["id-bin", "id-core"])
        meta_by_dest = {name: m for name, _ in lc.DESTINATIONS}
        lock = {
            ("hodei-boards", "0.1.0"): {"name": "hodei-boards",
                                        "version": "0.1.0"},
            ("hodei-boards-core", "0.1.0"): {
                "name": "hodei-boards-core", "version": "0.1.0"},
            ("dep", "1.0.0"): {
                "name": "dep", "version": "1.0.0",
                "source": "registry+https://github.com/rust-lang/crates.io-index",
                "checksum": "abc123"},
        }
        if lock_extra:
            lock.update(lock_extra)
        return lc.build_inventory(
            self.root, lock, meta_by_dest, lc.HOST_TARGET,
            workspace_license, [], [], [])

    def component(self, inv, name):
        return next(c for c in inv["components"] if c["name"] == name)

    def test_complete_tree_passes(self):
        inv = self.build()
        self.assertEqual(inv["findings"], [])
        for comp in inv["components"]:
            self.assertEqual(comp["status"], "ok", comp)
        dep = self.component(inv, "dep")
        self.assertEqual(dep["election"][0]["covering_file"], "LICENSE-MIT")
        self.assertIn("abc123", dep["provenance"])

    def test_workspace_root_license_covers_member(self):
        inv = self.build()
        core = self.component(inv, "hodei-boards-core")
        self.assertEqual(core["election"][0]["covering_file"], "LICENSE")

    def test_removed_text_blocks(self):
        inv = self.build(dep_files={"LICENSE-APACHE": "Apache\n"})
        dep = self.component(inv, "dep")
        self.assertEqual(dep["status"], "blocked")
        self.assertIn("missing-text", dep["reasons"])
        self.assertTrue(any(f["category"] == "missing-text"
                            for f in inv["findings"]))

    def test_unknown_component_blocks(self):
        ghost_dir = self.root / "registry" / "ghost-2.0.0"
        write_files(ghost_dir, {"LICENSE-MIT": "MIT\n"})
        ghost = pkg("id-ghost", "ghost", "2.0.0", "MIT", ghost_dir,
                    source="registry+https://github.com/rust-lang/crates.io-index")
        inv = self.build(extra_packages=[ghost],
                         extra_edges={"id-bin": [("id-ghost", None)]})
        # Rewire: bin must actually depend on ghost in the fixture.
        self.assertTrue(any(f["category"] == "unknown-not-in-lock"
                            for f in inv["findings"]))

    def test_lock_only_package_is_omitted_other_target(self):
        inv = self.build(lock_extra={
            ("winonly", "9.9.9"): {"name": "winonly", "version": "9.9.9"}})
        self.assertIn({"name": "winonly", "version": "9.9.9"},
                      inv["omitted_other_target"])

    def test_member_license_mismatch_with_workspace_blocks(self):
        inv = self.build(member_license="Apache-2.0",
                         workspace_license="MIT")
        core = self.component(inv, "hodei-boards-core")
        self.assertEqual(core["status"], "blocked")


class VendorTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.vendor = self.root / "vendor" / "vend"
        self.registry = self.root / "registry" / "vend-1.0.0"
        write_files(self.vendor, {
            "Cargo.toml": '[package]\nname = "vend"\nversion = "1.0.0"\n'
                          'license = "MIT/Apache-2.0"\n',
            "Cargo.toml.orig": '[package]\nname = "vend"\nversion = "1.0.0"\n'
                               'license = "MIT/Apache-2.0"\n',
            "src/lib.rs": "pub fn f() {}\n",
        })
        write_files(self.registry, {"src/lib.rs": "pub fn f() {}\n"})

    def tearDown(self):
        self.tmp.cleanup()

    def check(self):
        return lc.check_vendors(
            self.root, [{"name": "vend", "path": "vendor/vend"}],
            cache_lookup=lambda n, v: self.registry)

    def test_identical_vendor_attributed(self):
        records, findings = self.check()
        self.assertEqual(records[0]["status"], "identical")
        self.assertEqual(findings, [])

    def test_documented_maxvalue_adjustment_attributed(self):
        write_files(self.registry,
                    {"src/lib.rs": "let n = usize::max_value();\n"})
        write_files(self.vendor,
                    {"src/lib.rs": "let n = usize::MAX;\n"})
        records, findings = self.check()
        self.assertEqual(records[0]["status"], "normalized-only")
        self.assertEqual(findings, [])

    def test_extra_difference_blocks(self):
        write_files(self.vendor, {"src/lib.rs": "pub fn g() {}\n"})
        records, findings = self.check()
        self.assertEqual(records[0]["status"], "differ")
        self.assertTrue(any(f["category"] == "vendor-unattributed"
                            for f in findings))

    def test_missing_registry_original_blocks(self):
        records, findings = lc.check_vendors(
            self.root, [{"name": "vend", "path": "vendor/vend"}],
            cache_lookup=lambda n, v: None)
        self.assertTrue(any(f["category"] == "vendor-unattributed"
                            for f in findings))


class ExternalTextTests(unittest.TestCase):
    """Attributed external texts (compat/evidence/hdb-278/texts/)."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        write_files(self.root, {"LICENSE": "MIT License\n"})
        self.dep_dir = self.root / "registry" / "dep-1.0.0"
        self.dep_dir.mkdir(parents=True)
        self.texts = self.root / "texts"
        self.text_rel = "dep-1.0.0/LICENSE-MIT"
        self.text_body = "MIT License\n\nCopyright (c) 2026 Example\n"
        write_files(self.texts, {self.text_rel: self.text_body})
        import hashlib
        self.sha = hashlib.sha256(
            self.text_body.encode("utf-8")).hexdigest()
        self.entry = {
            "crate": "dep", "version": "1.0.0", "license": "MIT",
            "file": self.text_rel, "sha256": self.sha,
            "source": {"kind": "url",
                       "url": "https://example.invalid/dep/LICENSE-MIT",
                       "ref": "v1.0.0"},
        }

    def tearDown(self):
        self.tmp.cleanup()

    def build(self, entry=None, index=None):
        packages = [
            pkg("id-bin", "hodei-boards", "0.1.0", "MIT",
                self.root / "crates" / "hodei-boards"),
            pkg("id-dep", "dep", "1.0.0", "MIT OR Apache-2.0",
                self.dep_dir,
                source="registry+https://github.com/rust-lang/crates.io-index"),
        ]
        (self.root / "crates" / "hodei-boards").mkdir(
            parents=True, exist_ok=True)
        m = meta(packages, {"id-bin": [("id-dep", None)]},
                 ["id-bin"])
        meta_by_dest = {name: m for name, _ in lc.DESTINATIONS}
        lock = {
            ("hodei-boards", "0.1.0"): {"name": "hodei-boards",
                                        "version": "0.1.0"},
            ("dep", "1.0.0"): {
                "name": "dep", "version": "1.0.0", "checksum": "abc123"},
        }
        if index is None:
            index = {}
            if entry is not None:
                key = (entry["crate"], entry["version"], entry["license"])
                index[key] = [entry]
        return lc.build_inventory(
            self.root, lock, meta_by_dest, lc.HOST_TARGET, "MIT",
            [], [], [], external_index=index, texts_dir=self.texts)

    def dep_component(self, inv):
        return next(c for c in inv["components"] if c["name"] == "dep")

    def test_valid_external_text_covers_leaf(self):
        inv = self.build(entry=dict(self.entry))
        dep = self.dep_component(inv)
        self.assertEqual(dep["status"], "ok")
        elected = dep["election"][0]
        self.assertEqual(elected["covering_kind"], "external")
        self.assertEqual(elected["external_file"], self.text_rel)
        self.assertEqual(elected["external_sha256"], self.sha)

    def test_missing_registry_entry_blocks(self):
        inv = self.build()
        self.assertEqual(self.dep_component(inv)["status"], "blocked")

    def test_wrong_version_blocks(self):
        entry = dict(self.entry, version="9.9.9")
        inv = self.build(entry=entry)
        self.assertEqual(self.dep_component(inv)["status"], "blocked")

    def test_wrong_license_branch_blocks(self):
        entry = dict(self.entry, license="Apache-2.0")
        inv = self.build(entry=entry)
        self.assertEqual(self.dep_component(inv)["status"], "blocked")

    def test_sha_mismatch_blocks(self):
        write_files(self.texts, {self.text_rel: "tampered\n"})
        inv = self.build(entry=dict(self.entry))
        dep = self.dep_component(inv)
        self.assertEqual(dep["status"], "blocked")
        self.assertTrue(any("sha256 mismatch" in f["detail"]
                            for f in inv["findings"]))

    def test_incomplete_source_blocks(self):
        entry = dict(self.entry,
                     source={"kind": "url", "url": "https://x.invalid/L"})
        inv = self.build(entry=entry)
        self.assertEqual(self.dep_component(inv)["status"], "blocked")

    def test_path_escape_blocks(self):
        ok, why = lc.validate_external_entry(
            dict(self.entry, file="../escape"), self.texts,
            "dep", "1.0.0", "MIT")
        self.assertFalse(ok)
        self.assertIn("relative path", why)


if __name__ == "__main__":
    unittest.main(verbosity=2)
