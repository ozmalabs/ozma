"""Tests for graph/extract.py (verification, shape hashing, token census)."""

from __future__ import annotations

import hashlib
import json
import sys
from collections import Counter
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import extract as ex


class FakeNode:
    """Minimal stand-in for a tree-sitter node used by pure helper tests."""

    def __init__(self, node_type: str, children=None, named=True, text: str = ""):
        self.type = node_type
        self.children = children or []
        self.is_named = named
        self.child_count = len(self.children)
        self.text = text.encode("utf-8")

    @property
    def is_missing(self):
        return False


def test_region_shape_uses_only_node_types_not_identifier_values():
    left = FakeNode(
        "arrow_function",
        [
            FakeNode("identifier", text="alpha"),
            FakeNode("statement_block", [FakeNode("identifier", text="beta")]),
        ],
    )
    right = FakeNode(
        "arrow_function",
        [
            FakeNode("identifier", text="completelyDifferent"),
            FakeNode("statement_block", [FakeNode("identifier", text="values")]),
        ],
    )
    hash_left, count_left, preview_left = ex.region_shape(left)
    hash_right, count_right, preview_right = ex.region_shape(right)
    assert hash_left == hash_right
    assert count_left == count_right == 4
    assert (
        preview_left
        == preview_right
        == "arrow_function identifier statement_block identifier"
    )
    assert "alpha" not in preview_left and "beta" not in preview_left
    other = FakeNode("arrow_function", [FakeNode("identifier", text="alpha")])
    assert ex.region_shape(other)[0] != hash_left


def test_feature_counters_classify_key_mechanisms():
    counts: Counter = Counter()
    ex.features_for_identifier("MessageStore", "identifier", counts)
    ex.features_for_identifier("SearchMessageStore", "property_identifier", counts)
    ex.features_for_identifier("useVirtualFocus", "property_identifier", counts)
    ex.features_for_identifier("isVirtualizedList", "property_identifier", counts)
    ex.features_for_identifier("memoize", "property_identifier", counts)
    ex.features_for_identifier("memoizedState", "property_identifier", counts)
    ex.features_for_identifier("cache", "identifier", counts)
    ex.features_for_identifier("_cachedIds", "identifier", counts)
    ex.features_for_identifier("WeakMap", "identifier", counts)
    ex.features_for_string("MessageStore", counts)
    ex.features_for_string("SearchMessageStore", counts)
    ex.features_for_string("CacheStore", counts)
    ex.features_for_string("useVirtualFocus", counts)

    assert counts[("exact_identifier", "identifier", "MessageStore")] == 1
    assert (
        counts[
            (
                "message_store_identifier_substring",
                "property_identifier",
                "SearchMessageStore",
            )
        ]
        == 1
    )
    assert (
        counts[
            (
                "virtualization_identifier_family",
                "property_identifier",
                "useVirtualFocus",
            )
        ]
        == 1
    )
    assert (
        counts[
            (
                "virtualization_identifier_family",
                "property_identifier",
                "isVirtualizedList",
            )
        ]
        == 1
    )
    assert counts[("exact_identifier", "property_identifier", "memoize")] == 1
    assert (
        counts[("memoize_identifier_family", "property_identifier", "memoizedState")]
        == 1
    )
    assert counts[("cache_identifier_family", "identifier", "cache")] == 1
    assert counts[("cache_identifier_family", "identifier", "_cachedIds")] == 1
    assert counts[("exact_identifier", "identifier", "WeakMap")] == 1
    assert counts[("collection_constructor_token", "identifier", "WeakMap")] == 1
    assert counts[("exact_string", "string", "MessageStore")] == 1
    assert counts[("message_store_string_family", "string", "SearchMessageStore")] == 1
    assert counts[("exact_string", "string", "CacheStore")] == 1
    assert counts[("virtualization_string_family", "string", "useVirtualFocus")] == 1


def test_verify_inputs_checks_manifest_hashes_and_html(tmp_path):
    assets = tmp_path / "assets"
    assets.mkdir()
    js = b"export const x = 1;\n"
    (assets / "a.1234.js").write_bytes(js)
    (assets / "extra.js").write_bytes(b"// extra\n")
    html = b'<script src="/assets/a.1234.js"></script><link href="/assets/a.css">'
    app_html = tmp_path / "app.html"
    app_html.write_bytes(html)
    manifest = {
        "html_sha256": hashlib.sha256(html).hexdigest(),
        "urls": {
            "/assets/a.1234.js": {
                "sha256": hashlib.sha256(js).hexdigest(),
                "bytes": len(js),
            },
        },
    }
    manifest_path = tmp_path / "manifest.json"
    manifest_path.write_text(json.dumps(manifest))

    meta, summary = ex.verify_inputs(assets, manifest_path, app_html)
    meta_dict = dict(meta)
    assert summary["manifest_ok"] == 1
    assert summary["manifest_mismatches"] == []
    assert summary["html_ok"] is True
    assert summary["local_js"] == 2
    assert summary["extra_local"] == ["extra.js"]
    assert summary["html_refs"] == {"unique": 2, "present": 1, "missing": 1}
    assert meta_dict["app_html_hash_matches_manifest"] == "true"
    assert meta_dict["manifest_extra_local_js_files"] == "1"

    # Tampered asset is reported, not silently accepted.
    (assets / "a.1234.js").write_bytes(b"export const x = 2;\n")
    _, bad = ex.verify_inputs(assets, manifest_path, app_html)
    assert bad["manifest_ok"] == 0
    assert bad["manifest_mismatches"][0]["reason"] == "hash_or_size_mismatch"


def test_extract_file_with_real_parser_produces_regions_and_features(tmp_path):
    js_bindings = pytest.importorskip("ozagia.index.js_bindings")
    source = (
        "class Demo extends Store {\n"
        '  static displayName = "MessageStore";\n'
        "  getValue(e) { return e.value; }\n"
        "}\n"
        "const arrow = (x) => x + 1;\n"
        "const opts = { useVirtualFocus: true, isVirtualizedList: true, memoize: fn };\n"
        "const c = new WeakMap();\n"
        "function wrap() { return 1; }\n"
    )
    path = tmp_path / "demo.chunk.js"
    path.write_text(source)
    rows, stats = ex.extract_file(path, js_bindings)
    assert stats["status"] == "ok"
    assert stats["has_error"] == "false"
    assert stats["regions"] == 4  # class + method + arrow + function declaration
    kinds = Counter()
    region_types = Counter()
    features = Counter()
    for row in rows:
        fields = row.split("\t")
        if fields[0] == "REGION":
            kinds[fields[2]] += 1
            region_types[fields[3]] += 1
            # Preview holds node type names only; no identifier values.
            assert "Demo" not in fields[6]
            assert "MessageStore" not in fields[6]
        elif fields[0] == "FEATURE":
            features[(fields[2], fields[4])] += int(fields[5])
    assert kinds == {"function": 3, "class": 1}
    assert region_types["class_declaration"] == 1
    assert region_types["method_definition"] == 1
    assert region_types["arrow_function"] == 1
    assert region_types["function_declaration"] == 1
    assert features[("exact_string", "MessageStore")] == 1
    assert features[("message_store_string_family", "MessageStore")] == 1
    assert features[("exact_identifier", "useVirtualFocus")] == 1
    assert features[("exact_identifier", "isVirtualizedList")] == 1
    assert features[("exact_identifier", "memoize")] == 1
    assert features[("exact_identifier", "WeakMap")] == 1
    assert features[("raw_substring", "MessageStore")] == 1


def test_parse_failure_is_recorded_without_crashing(tmp_path):
    class BrokenParser:
        def parse(self, source, name):
            raise RuntimeError("parser exploded")

    path = tmp_path / "bad.js"
    path.write_text("const x = 1;")
    rows, stats = ex.extract_file(path, BrokenParser())
    assert stats["status"] == "parse_error"
    assert rows[0].startswith("FILE\tbad.js\t")
    assert "RuntimeError: parser exploded" in rows[0]


def test_generated_graph_report_if_present_has_expected_census():
    report_path = Path(__file__).resolve().parent / "results" / "graph_report.json"
    if not report_path.is_file():
        pytest.skip("graph_report.json not generated yet")
    report = json.loads(report_path.read_text())
    assets = report["assets"]
    assert assets["js_files_total"] == 312
    assert assets["js_bytes_total"] == 18714127
    assert assets["parsed_ok"] == 312
    assert assets["parse_failures"] == 0
    assert report["input_verification"]["manifest_asset_mismatches"] == "0"
    assert report["input_verification"]["app_html_hash_matches_manifest"] == "true"
    regions = report["regions"]
    assert regions["function_regions"] > 0
    assert regions["class_regions"] > 0
    groups = report["structural_groups"]
    assert groups["repeated_group_count"] > 0
    assert len(groups["representative_groups"]) == groups["top_groups_returned"]
    census = report["feature_census"]
    assert census["MessageStore"]["exact_identifier_tokens"] == 0
    assert census["MessageStore"]["exact_string_literals"] == 2
    assert census["useVirtual"]["exact_identifier_tokens"] == 0
    assert census["useVirtual"]["identifier_tokens_containing_useVirtual"] == 7
    assert census["memoize"]["exact_identifier_tokens"] == 20
    assert census["caches"]["identifier_tokens_containing_cache_ci_total"] > 0
    # Structural previews must be node-type names only, never source identifiers.
    for group in groups["representative_groups"]:
        preview = group["shape_preview_node_types"]
        assert preview.split()[0] == group["region_type"]
        assert "MessageStore" not in preview
        assert "useVirtualFocus" not in preview
