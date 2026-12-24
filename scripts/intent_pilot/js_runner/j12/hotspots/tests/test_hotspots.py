#!/usr/bin/env python3
"""Tests for J12 hotspot resolution, UTF-16/CDP mapping and sanitized evidence.

Run with the Ozagia virtual-environment interpreter from the hotspots
directory:

    ozagia/.venv/bin/python tests/test_hotspots.py
"""

from __future__ import annotations

import copy
import json
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
import extract as ex

try:
    from ozagia.index.js_bindings import parse as oz_parse
except Exception as error:  # pragma: no cover
    raise SystemExit(f"run with ozagia/.venv/bin/python: {error}") from error


SYNTHETIC_SOURCE = (
    'const emoji = "😀é中"; function first(z) { return z; }\r\n'
    'const obj = { label: "😀é", render: function synthetic(a) { '
    'let out = []; '
    'for (let i = 0; i < a.length; i++) { '
    'out.push(Object.freeze({n: a[i]})); '
    '} return out; } };\r\n'
)


class MultiBytePositionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.data = SYNTHETIC_SOURCE.encode("utf-8")
        self.source_map = ex.SourceMap(self.data)
        self.bytes = self.data

    def test_cdp_zero_based_line_and_utf16_column_correction(self) -> None:
        lines = self.data.split(b"\n")
        line0 = lines[0]
        target = b"function first"
        byte_in_line = line0.index(target)
        byte_offset = self.source_map.starts[0] + byte_in_line
        text0 = line0.decode("utf-8")
        char_index = len(line0[:byte_in_line].decode("utf-8"))
        utf16_col = len(text0[:char_index].encode("utf-16-le")) // 2
        self.assertGreater(byte_in_line, utf16_col)
        resolved = self.source_map.resolve_report_position(1, utf16_col + 1)
        self.assertEqual(resolved["byte_offset"], byte_offset)
        self.assertEqual(resolved["raw_line"], 0)
        self.assertEqual(resolved["raw_column_utf16"], utf16_col)
        self.assertGreater(resolved["utf16_byte_delta"], 0)
        self.assertEqual(self.bytes[byte_offset:byte_offset + len(target)], target)

        # If the column were interpreted as a byte or code-point count instead
        # of UTF-16 units, it would not land on the ASCII function start.
        wrong_value = self.source_map.resolve_report_position(1, byte_in_line + 1)
        self.assertNotEqual(wrong_value["byte_offset"], byte_offset)

    def test_second_line_crlf_and_astral_surrogate_pair(self) -> None:
        lines = self.data.split(b"\n")
        line1 = lines[1]
        target = b"function synthetic"
        byte_in_line = line1.index(target)
        byte_offset = self.source_map.starts[1] + byte_in_line
        text1 = line1.decode("utf-8")
        char_index = len(line1[:byte_in_line].decode("utf-8"))
        utf16_col = len(text1[:char_index].encode("utf-16-le")) // 2
        resolved = self.source_map.resolve_report_position(2, utf16_col + 1)
        self.assertEqual(resolved["byte_offset"], byte_offset)
        self.assertEqual(resolved["raw_line"], 1)
        self.assertEqual(resolved["utf16_byte_delta"], byte_in_line - utf16_col)
        self.assertGreater(resolved["utf16_byte_delta"], 0)
        self.assertEqual(self.bytes[byte_offset:byte_offset + len(target)], target)

        # A report column inside the astral character's surrogate pair fails.
        emoji_index = text1.index("😀")
        emoji_utf16 = len(text1[:emoji_index].encode("utf-16-le")) // 2
        with self.assertRaises(ValueError):
            self.source_map.resolve_report_position(2, emoji_utf16 + 2)
        # The second surrogate unit is valid as the position after the emoji.
        after_emoji = self.source_map.resolve_report_position(2, emoji_utf16 + 3)
        self.assertTrue(after_emoji["byte_offset"] > self.source_map.starts[1])
        with self.assertRaises(ValueError):
            self.source_map.resolve_report_position(2, len(text1) + 5)
        with self.assertRaises(ValueError):
            self.source_map.resolve_report_position(0, 1)
        with self.assertRaises(ValueError):
            self.source_map.resolve_report_position(99, 1)

    def test_invalid_utf8_source_is_rejected(self) -> None:
        with self.assertRaises(ValueError):
            ex.SourceMap(b"const x = \xff;\n")

    def test_position_roundtrip_for_multibyte_lines(self) -> None:
        for byte_offset in (
            0,
            self.data.index(b"function synthetic"),
            self.data.index("😀".encode()),
            self.data.index("中".encode()),
            self.source_map.starts[1],
            self.source_map.starts[1] + len(b"const emoji = "),
        ):
            line, column = self.source_map.position_for_offset(byte_offset)
            resolved = self.source_map.resolve_report_position(line, column)
            self.assertEqual(resolved["byte_offset"], byte_offset)

    def test_multibyte_ast_resolution_and_region_facts(self) -> None:
        tree = oz_parse(self.data, "source.js")
        root = tree.root_node
        self.assertIsNotNone(root)
        self.assertFalse(root.has_error)
        offset = self.data.index(b"function synthetic") + len(b"function synthetic")
        line, column = self.source_map.position_for_offset(offset)
        resolved = self.source_map.resolve_report_position(line, column)
        self.assertEqual(resolved["byte_offset"], offset)
        node = ex.node_at_offset(root, offset)
        self.assertEqual(node.type, "(")
        primary = ex.primary_region(node)
        self.assertIsNotNone(primary)
        self.assertEqual(primary.type, "function_expression")
        rid = ex.region_id_for(self.source_map, primary)
        self.assertRegex(
            rid, r"^function_expression:\d+:\d+:\d+:\d+$"
        )
        facts = ex.extract_region_facts(self.source_map, primary)
        self.assertTrue(facts["clean"])
        self.assertTrue(facts["evidence_complete"])
        self.assertEqual(facts["loop_count"], 1)
        self.assertEqual(facts["loop_kinds"].get("for_statement"), 1)
        self.assertEqual(facts["builtin_operations"].get("Object.freeze"), 1)
        self.assertGreaterEqual(facts["allocation_count"], 2)
        self.assertIn("object", facts["allocation_kinds"])
        self.assertIn("array", facts["allocation_kinds"])
        self.assertIn("update_expression", facts["dynamic_boundaries"])
        self.assertIn("computed_member_access", facts["dynamic_boundaries"])
        self.assertIn("node_kinds", facts)
        self.assertNotIn("synthetic", json.dumps(facts))
        self.assertNotIn("emoji", json.dumps(facts))
        ex.assert_sanitized(facts)

    def test_source_map_columns_use_utf16_not_utf8_bytes(self) -> None:
        line, column = self.source_map.position_for_offset(
            self.data.index(b"function synthetic")
        )
        self.assertEqual(line, 2)
        text_line = self.source_map.line_content(1)
        byte_index = text_line.index("function synthetic")
        self.assertLess(column - 1, len(text_line[:byte_index].encode("utf-8")))
        self.assertEqual(
            column - 1,
            len(text_line[:byte_index].encode("utf-16-le")) // 2,
        )


class ReportAndSanitizationTests(unittest.TestCase):
    def _sample_report(self, gc_value: str) -> dict:
        positions = [
            {
                "script_label": "app_bundle",
                "line": 2,
                "column": 7,
                "samples": 11,
                "segments_present": 3,
                "repeated_across_segments": True,
            },
            {
                "script_label": "app_bundle",
                "line": 3,
                "column": 9,
                "samples": 5,
                "segments_present": 2,
                "repeated_across_segments": False,
            },
        ]
        return {
            "schema": ex.PROFILING_SCHEMA,
            "no_timing_claims": True,
            "pins": {
                "app_sha256": ex.PINNED_APP_SHA256,
            },
            "arms": {
                "loader_default": {
                    "cpu_profile": {
                        "app_source_positions": positions,
                        "categories": {"app_js": {"samples": 100}},
                        "segments_closed": 10,
                    },
                    "gc": {"kind_map": {gc_value: 7}, "by_kind": {gc_value: 7}},
                },
                "loader_optimize": {
                    "cpu_profile": {
                        "app_source_positions": positions,
                        "categories": {"app_js": {"samples": 200}},
                        "segments_closed": 20,
                    },
                    "gc": {"kind_map": {gc_value: 99}, "by_kind": {gc_value: 99}},
                },
            },
        }

    def test_gc_subtype_labels_are_ignored_by_position_loader(self) -> None:
        one, arms_one = ex.load_profiling_positions(self._sample_report("GC_ALPHA"))
        two, arms_two = ex.load_profiling_positions(self._sample_report("GC_BETA"))
        self.assertEqual(one, two)
        self.assertEqual(arms_one, arms_two)
        serialized = json.dumps({
            f"{key[0]}:{key[1]}": value for key, value in one.items()
        }) + json.dumps(arms_one)
        self.assertNotIn("GC_ALPHA", serialized)
        self.assertNotIn("GC_BETA", serialized)
        self.assertEqual(one[(2, 7)]["arm_samples"], {
            "loader_default": 11,
            "loader_optimize": 11,
        })

    def test_generated_report_is_sanitized_and_abstains(self) -> None:
        output = ROOT / "results" / "hotspots.json"
        if not output.is_file():
            self.skipTest("results/hotspots.json has not been generated yet")
        raw = output.read_text(encoding="utf-8")
        report = json.loads(raw)
        self.assertEqual(report["schema"], ex.REPORT_SCHEMA)
        self.assertEqual(report["inputs"]["source_sha256"], ex.PINNED_APP_SHA256)
        self.assertEqual(report["inputs"]["source_bytes"], ex.PINNED_APP_BYTES)
        self.assertTrue(report["method"]["gc_subtype_labels_ignored"])
        self.assertEqual(report["method"]["gc_subtype_label_fields_used"], 0)
        self.assertTrue(report["method"]["report_line_is_cdp_plus_one"])
        self.assertEqual(report["method"]["column_encoding"], "utf-16")
        self.assertTrue(report["method"]["utf16_byte_correction"])
        self.assertEqual(
            report["method"]["existing_graph_pattern_catalog"],
            "unavailable_no_rust_verifier",
        )
        self.assertFalse(
            report["method"]["existing_graph_pattern_exhaustive_search_performed"]
        )
        self.assertTrue(report["method"]["existing_graph_pattern_claims_rejected"])
        self.assertEqual(report["method"]["parser_api"], "ozagia.index.js_bindings.parse")
        self.assertEqual(report["decision"]["dominant_position"], {
            "line": 4948,
            "column": 7539,
        })
        self.assertEqual(report["decision"]["decision"], "abstain")
        self.assertFalse(report["decision"]["qualified_for_narrow_reuse"])
        self.assertFalse(report["decision"]["application_changed"])
        self.assertFalse(report["decision"]["replacement_implemented"])
        self.assertFalse(report["decision"]["runtime_reuse_authorized"])
        pattern_info = report["decision"]["exact_existing_graph_patterns"]
        self.assertEqual(pattern_info["catalog_status"], "unavailable")
        self.assertEqual(pattern_info["catalog_verifier"], "none")
        self.assertFalse(pattern_info["exhaustive_search_performed"])
        self.assertEqual(
            pattern_info["search_scope"], "not_performed_catalog_unavailable"
        )
        self.assertFalse(pattern_info["matched"])
        self.assertFalse(pattern_info["match_evaluated"])
        self.assertEqual(pattern_info["matched_pattern_ids"], [])
        self.assertFalse(
            report["decision"]["gates"][
                "exact_existing_graph_pattern_catalog_available"
            ]
        )
        self.assertFalse(
            report["decision"]["gates"][
                "exact_existing_graph_pattern_exhaustive_search_performed"
            ]
        )
        reasons = report["decision"]["reasons"]
        self.assertIn("exact_existing_graph_pattern_catalog_unavailable", reasons)
        self.assertIn(
            "exact_existing_graph_pattern_exhaustive_search_not_performed", reasons
        )
        self.assertIn("exact_existing_graph_pattern_match_not_evaluated", reasons)
        self.assertNotIn("exact_existing_graph_pattern_unmatched", reasons)
        self.assertGreater(report["aggregates"]["unique_positions"], 10)
        dominant = report["dominant_region"]["region"]
        self.assertEqual(dominant["region_id"], "function_expression:4948:7531:4948:8495")
        self.assertGreater(dominant["loop_count"], 0)
        self.assertGreater(dominant["allocation_count"], 0)
        self.assertGreater(dominant["dynamic_boundary_total"], 0)
        self.assertGreater(dominant["builtin_operation_total"], 0)
        ex.assert_sanitized(report, "stored report")
        for forbidden in (
            "node_modules",
            "/tmp/",
            "/home/",
            "/applications/",
            "const record_",
            "CTXMARK",
            "ENDREPLY",
        ):
            self.assertNotIn(forbidden, raw)
        self.assertNotIn('"gc":', raw)
        self.assertNotIn("function synthetic", raw)

    def test_sanitizer_rejects_source_snippets_with_multibyte(self) -> None:
        for bad in (
            'const x = "😀";',
            "function synthetic() {}",
            "/tmp/private",
            "line1\nline2",
        ):
            self.assertFalse(ex.string_is_sanitized(bad))
        self.assertTrue(ex.string_is_sanitized("function_expression:4948:7531:4948:8495"))
        self.assertTrue(ex.string_is_sanitized("Object.freeze"))

    def test_build_facts_rejects_wrong_app_pin(self) -> None:
        report_path = ROOT.parent / "profiling" / "results" / "j12_profiling_report.json"
        with self.assertRaises(ValueError):
            ex.build_facts(report_path, Path(__file__))

    def test_rust_rejects_fabricated_ids_for_both_supplied_states(self) -> None:
        report_path = ROOT.parent / "profiling" / "results" / "j12_profiling_report.json"
        facts = ex.build_facts(report_path, ex.DEFAULT_APP)
        self.assertFalse(
            facts["pattern_gate"]["exact_existing_graph_patterns_supplied"]
        )
        self.assertEqual(facts["pattern_gate"]["catalog_status"], "unavailable")
        self.assertFalse(facts["pattern_gate"]["exhaustive_search_performed"])
        self.assertEqual(facts["pattern_gate"]["matched_pattern_ids"], [])
        for supplied in (False, True):
            for fabricated in (
                "function_expression:1:1:1:20",
                "fabricated_pattern_id",
            ):
                mutated = copy.deepcopy(facts)
                mutated["pattern_gate"][
                    "exact_existing_graph_patterns_supplied"
                ] = supplied
                mutated["pattern_gate"]["matched_pattern_ids"] = [fabricated]
                with self.assertRaises(SystemExit):
                    ex.run_builder(mutated, ex.DEFAULT_BUILDER)
        unsupported_claim = copy.deepcopy(facts)
        unsupported_claim["pattern_gate"][
            "exact_existing_graph_patterns_supplied"
        ] = True
        with self.assertRaises(SystemExit):
            ex.run_builder(unsupported_claim, ex.DEFAULT_BUILDER)
        unavailable_search = copy.deepcopy(facts)
        unavailable_search["pattern_gate"]["exhaustive_search_performed"] = True
        with self.assertRaises(SystemExit):
            ex.run_builder(unavailable_search, ex.DEFAULT_BUILDER)


if __name__ == "__main__":
    unittest.main(verbosity=2)
