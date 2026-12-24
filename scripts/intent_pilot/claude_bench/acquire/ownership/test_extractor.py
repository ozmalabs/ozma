#!/usr/bin/env python3
"""Tests for the JSON-only ownership graph extractor/exporter."""

import hashlib
import json
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import extract_ownership_graph as extractor


class ExtractorTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.source = HERE.parent / "terminal-claude-long.json"
        cls.graph, cls.measurements, cls.provenance = (
            extractor.build_graph_and_measurements(cls.source)
        )

    def test_checked_in_exports_match_extractor(self):
        checked_graph = json.loads((HERE / "graph.json").read_text(encoding="utf-8"))
        checked_measurements = json.loads(
            (HERE / "measurements.json").read_text(encoding="utf-8")
        )
        self.assertEqual(checked_graph, self.graph)
        self.assertEqual(checked_measurements, self.measurements)

    def test_turn_shape_and_measured_accounting(self):
        self.assertEqual(self.graph["schema"], extractor.GRAPH_SCHEMA)
        self.assertEqual(self.graph["session"]["turns"], 650)
        self.assertEqual(self.graph["session"]["response_lines"], 1000)
        self.assertTrue(self.graph["session"]["id"].startswith("owned-"))

        evidence = json.loads(self.source.read_text(encoding="utf-8"))
        rows = evidence["rows"]
        turns = [row for row in rows if row["turn"] >= 1]
        history = sum(row["response_bytes"] for row in turns)
        last = rows[-1]
        self.assertEqual(self.provenance["turns"], 650)
        self.assertEqual(self.provenance["response_lines"], 1000)
        self.assertEqual(self.provenance["history_response_bytes"], history)
        self.assertEqual(self.provenance["measured_pss_bytes"], last["Pss"] * 1024)
        self.assertEqual(self.provenance["anonymous_pss_bytes"], last["Pss_Anon"] * 1024)
        self.assertEqual(self.provenance["file_pss_bytes"], last["Pss_File"] * 1024)

        by_id = {node["id"]: node for node in self.graph["nodes"]}
        measured = {node["id"]: node for node in self.measurements["nodes"]}
        self.assertEqual(
            measured["session.transcript.messages"]["resident_bytes"], history
        )
        self.assertEqual(
            measured["host.shared.runtime_pages"]["resident_bytes"],
            last["Pss_File"] * 1024,
        )
        self.assertEqual(
            sum(node["resident_bytes"] for node in measured.values()),
            last["Pss"] * 1024,
        )
        self.assertEqual(
            sum(node["pss_bytes"] for node in measured.values()),
            last["Pss"] * 1024,
        )
        self.assertEqual(set(by_id), set(measured))
        for node in by_id.values():
            self.assertIsInstance(node["owner"], str)
            self.assertTrue(node["owner"])
            self.assertIn(
                node["lifetime"],
                {
                    "persistent",
                    "session",
                    "turn",
                    "request",
                    "operation",
                    "process",
                },
            )
            self.assertIn(
                node["mutability"], {"immutable", "mutable", "append_only"}
            )
            # The extractor exports input facts only; classification is in Rust.
            self.assertNotIn("class", node)
            self.assertNotIn("reconstructible", node)

    def test_graph_digest_matches_canonical_json(self):
        canonical = json.dumps(
            self.graph, sort_keys=True, separators=(",", ":"), ensure_ascii=False
        ).encode("utf-8")
        self.assertEqual(
            self.measurements["graph_sha256"],
            hashlib.sha256(canonical).hexdigest(),
        )
        self.assertEqual(self.measurements["measured_turn"], 650)
        self.assertFalse(self.measurements["stale"])

    def test_cli_outputs_are_byte_deterministic(self):
        with tempfile.TemporaryDirectory() as tmp:
            graph_path = Path(tmp) / "graph.json"
            measurements_path = Path(tmp) / "measurements.json"
            graph, measurements, _ = extractor.build_graph_and_measurements(
                self.source
            )
            extractor.write_json(graph_path, graph)
            extractor.write_json(measurements_path, measurements)
            self.assertEqual(
                graph_path.read_text(encoding="utf-8"),
                (HERE / "graph.json").read_text(encoding="utf-8"),
            )
            self.assertEqual(
                measurements_path.read_text(encoding="utf-8"),
                (HERE / "measurements.json").read_text(encoding="utf-8"),
            )

    def test_representative_graph_has_expected_value_kinds(self):
        by_id = {node["id"]: node for node in self.graph["nodes"]}
        self.assertEqual(len(by_id), 22)
        self.assertEqual(
            by_id["pending.tool_operation"]["lifetime"], "operation"
        )
        self.assertTrue(by_id["pending.tool_operation"]["pending_side_effect"])
        self.assertFalse(by_id["pending.tool_operation"]["evictable"])
        self.assertTrue(by_id["session.credential_token"]["credential"])
        self.assertTrue(by_id["terminal.viewport.current"]["visible_current"])
        self.assertIn(
            {"from": "cache.prefix.rendered", "to": "cache.prefix.tokenized"},
            self.graph["alias_edges"],
        )
        reconstructible = {
            node_id
            for node_id, node in by_id.items()
            if node["reconstructible_from"]
        }
        self.assertIn("context.tokenized_prompt", reconstructible)
        self.assertIn("terminal.line_index", reconstructible)


if __name__ == "__main__":
    unittest.main()
