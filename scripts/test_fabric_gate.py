#!/usr/bin/env python3
"""Unit tests for the HDB-276 Fabric licence gate (scripts/fabric_gate.py).

Run with: python3 scripts/test_fabric_gate.py
"""

import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import fabric_gate as gate


def granted_record(**overrides):
    record = {
        "decision": "granted",
        "holder": "Test Holder",
        "fabric_revision": gate.FABRIC_REVISION,
        "proto_sha256": gate.PROTO_SHA256,
        "route": "permissive-additional",
        "notices": "",
    }
    record.update(overrides)
    return record


class EvaluateRecordTest(unittest.TestCase):
    def test_complete_granted_record_allows(self):
        allowed, reasons = gate.evaluate_record(granted_record(), gate.PROTO_SHA256)
        self.assertTrue(allowed, reasons)

    def test_pending_record_blocks(self):
        allowed, reasons = gate.evaluate_record(
            granted_record(decision="pending", route="none-approved"),
            gate.PROTO_SHA256,
        )
        self.assertFalse(allowed)
        self.assertTrue(any("decision" in r for r in reasons))

    def test_wrong_sha_blocks(self):
        allowed, _ = gate.evaluate_record(
            granted_record(proto_sha256="0" * 64), gate.PROTO_SHA256
        )
        self.assertFalse(allowed)

    def test_missing_holder_blocks(self):
        allowed, _ = gate.evaluate_record(granted_record(holder=""), gate.PROTO_SHA256)
        self.assertFalse(allowed)

    def test_agpl_route_without_notices_blocks(self):
        allowed, _ = gate.evaluate_record(
            granted_record(route="agpl-approved", notices=""), gate.PROTO_SHA256
        )
        self.assertFalse(allowed)

    def test_agpl_route_with_notices_allows(self):
        allowed, reasons = gate.evaluate_record(
            granted_record(route="agpl-approved", notices="legal/NOTICE-fabric.md"),
            gate.PROTO_SHA256,
        )
        self.assertTrue(allowed, reasons)

    def test_short_revision_blocks(self):
        allowed, _ = gate.evaluate_record(
            granted_record(fabric_revision="7f9da6b"), gate.PROTO_SHA256
        )
        self.assertFalse(allowed)


class ParseRecordTest(unittest.TestCase):
    def test_parses_repo_record_shape(self):
        text = (
            "```\ndecision: pending\nholder:\nroute: none-approved\n```\n"
            "Some prose: with a colon that is not a key\n"
        )
        record = gate.parse_record(text)
        self.assertEqual(record["decision"], "pending")
        self.assertEqual(record["holder"], "")
        self.assertEqual(record["route"], "none-approved")
        self.assertNotIn("prose", record)


class PackageListTest(unittest.TestCase):
    def test_proto_entry_is_violation(self):
        violations = gate.package_list_violations(
            ["src/main.rs", "proto/fabric_control.proto"]
        )
        self.assertEqual(len(violations), 1)

    def test_generated_stub_is_violation(self):
        violations = gate.package_list_violations(["src/pipelinek.fabric.control.v1.pb.rs"])
        self.assertEqual(len(violations), 1)

    def test_protocol_rs_is_not_a_violation(self):
        self.assertEqual(gate.package_list_violations(["src/mcp/protocol.rs"]), [])


class ConnectorGateFileTest(unittest.TestCase):
    def test_missing_record_blocks(self):
        with tempfile.TemporaryDirectory() as tmp:
            allowed, lines = gate.connector_gate(
                gate.SCRIPT_ROOT, Path(tmp) / "absent.md"
            )
        self.assertFalse(allowed)
        self.assertTrue(lines[0].startswith("BLOCKED"))

    def test_repo_record_is_pending_and_blocks(self):
        allowed, _ = gate.connector_gate(gate.SCRIPT_ROOT)
        self.assertFalse(allowed)

    def test_synthetic_granted_record_allows_via_file(self):
        actual = gate.boards_proto_sha256(gate.SCRIPT_ROOT)
        record = granted_record(proto_sha256=actual)
        text = "\n".join("%s: %s" % kv for kv in record.items())
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "record.md"
            path.write_text(text, encoding="utf-8")
            allowed, _ = gate.connector_gate(gate.SCRIPT_ROOT, path)
        self.assertTrue(allowed)


class PinTest(unittest.TestCase):
    def test_vendored_proto_matches_pin(self):
        self.assertEqual(
            gate.boards_proto_sha256(gate.SCRIPT_ROOT), gate.PROTO_SHA256
        )


if __name__ == "__main__":
    unittest.main()
