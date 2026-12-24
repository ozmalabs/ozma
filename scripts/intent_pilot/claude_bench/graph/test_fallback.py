#!/usr/bin/env python3
"""Tests, equivalence verification and negative controls for ts_fallback.js.

Run with the Ozagia virtual environment interpreter:

    ozagia/.venv/bin/python -m unittest discover -s ozma/scripts/intent_pilot/claude_bench/graph -p 'test_fallback.py' -v

The corpus-equivalence test parses every primary-parseable file with both the
pinned Ozagia tree-sitter TSX grammar and the TypeScript compiler fallback and
requires exact function metadata and canonical streams.  Integration tests run
census.py/check.py on synthetic sources containing a tree-sitter-unsupported
valid construct (resolved by fallback), a tree-sitter-parseable peer, and a
syntax-error negative control that both parsers must reject.
"""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import census
from ozagia.index.js_bindings import parse as oz_parse

NODE = "node"
TYPESCRIPT = census.DEFAULT_TYPESCRIPT
FALLBACK = HERE / "ts_fallback.js"
BINARY = HERE / "target" / "release" / "claude_bench_graph"
DEFAULT_SOURCE = Path("/tmp/opencode/claude-code-bench/mods")


def run_fallback(files: list[dict]) -> dict:
    process = subprocess.run(
        [NODE, str(FALLBACK), str(TYPESCRIPT)],
        input=json.dumps({"files": files}).encode("utf-8"),
        capture_output=True,
        check=False,
    )
    if process.returncode != 0:
        raise AssertionError(
            f"fallback exited {process.returncode}: "
            f"{process.stderr.decode('utf-8', errors='replace')}"
        )
    return json.loads(process.stdout)


def decode_pieces(encoded: str) -> list[str]:
    data = encoded.encode("utf-8")
    pieces: list[str] = []
    position = 0
    while position < len(data):
        colon = data.index(b":", position)
        length = int(data[position:colon])
        start = colon + 1
        pieces.append(data[start : start + length].decode("utf-8"))
        position = start + length
    return pieces


def expected_functions(path: Path, data: bytes) -> list[dict] | None:
    tree = oz_parse(data, path.name)
    if tree.root_node.has_error:
        return None
    functions: list[dict] = []
    stack = [(tree.root_node, 0)]
    while stack:
        node, depth = stack.pop()
        is_region = False
        if node.type in census.FUNCTION_TYPES and node.child_by_field_name("body") is not None:
            is_region = True
            exact, structural, token_count = census.extract_canonical(node, data)
            start_line = node.start_point[0] + 1
            end_line = node.end_point[0] + 1
            start_byte = int(node.start_byte)
            end_byte = int(node.end_byte)
            functions.append(
                {
                    "kind": node.type,
                    "name": census.region_name(node, data),
                    "start_line": start_line,
                    "end_line": end_line,
                    "start_byte": start_byte,
                    "end_byte": end_byte,
                    "nesting_depth": depth,
                    "token_count": token_count,
                    "canonical_token": exact,
                    "canonical_structural": structural,
                }
            )
        child_depth = depth + (1 if is_region else 0)
        for child in reversed(node.children):
            stack.append((child, child_depth))
    return functions


def run_python(script: str, *args: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(HERE / script), *args],
        capture_output=True,
        check=False,
        text=True,
    )


class FallbackTests(unittest.TestCase):
    def test_accepts_grammar_unsupported_syntax_and_preserves_stream_semantics(self) -> None:
        source_a = (
            "export type * from './types.js'\n"
            "type Pair = [first: string, second: number]\n"
            "export function pick(item: { value: number }, pair: Pair): number {\n"
            "  return item.value\n"
            "}\n"
        )
        source_b = (
            "export type * from './types.js'\n"
            "type Pair = [first: string, second: number]\n"
            "export function pick(entry: { value: number }, pair: Pair): number {\n"
            "  return entry.value\n"
            "}\n"
        )
        source_tsx = (
            "export type * from './types.js'\n"
            "export const View = (props: { label: string }) => (\n"
            "  <Text dimColor wrap=\"clip\"><span /></Text>\n"
            ")\n"
        )
        response = run_fallback(
            [
                {"path": "a.ts", "fileName": "a.ts", "text": source_a},
                {"path": "b.ts", "fileName": "b.ts", "text": source_b},
                {"path": "view.tsx", "fileName": "view.tsx", "text": source_tsx},
            ]
        )
        self.assertEqual(response["typescript_version"], "5.9.3")
        results = {item["path"]: item for item in response["results"]}
        for result in results.values():
            self.assertIs(result["ok"], True)
            self.assertNotIn("text", result)
        function_a = results["a.ts"]["functions"][0]
        function_b = results["b.ts"]["functions"][0]
        self.assertEqual(function_a["kind"], "function_declaration")
        self.assertEqual(function_a["name"], "pick")
        self.assertNotEqual(
            function_a["canonical_token"], function_b["canonical_token"]
        )
        self.assertEqual(
            function_a["canonical_structural"],
            function_b["canonical_structural"],
        )
        exact_a = decode_pieces(function_a["canonical_token"])
        structural_a = decode_pieces(function_a["canonical_structural"])
        self.assertIn("property_identifier:value", exact_a)
        self.assertIn("type_identifier:Pair", exact_a)
        self.assertIn("identifier:$0", structural_a)
        tsx_function = results["view.tsx"]["functions"][0]
        self.assertEqual(tsx_function["kind"], "arrow_function")
        self.assertEqual(tsx_function["name"], "View")
        tsx_pieces = decode_pieces(tsx_function["canonical_token"])
        self.assertIn("property_identifier:dimColor", tsx_pieces)
        self.assertIn("/>:/>", tsx_pieces)
        self.assertIn("</:</", tsx_pieces)

    def test_negative_control_rejects_invalid_typescript(self) -> None:
        invalid_sources = [
            "export type * from './types.js'\nexport function broken( {\n",
            "export const value = ;\n",
        ]
        response = run_fallback(
            [
                {"path": f"bad{index}.ts", "fileName": f"bad{index}.ts", "text": source}
                for index, source in enumerate(invalid_sources)
            ]
        )
        for result in response["results"]:
            self.assertIs(result["ok"], False)
            self.assertNotIn("functions", result)
            self.assertGreater(result["diagnostics"]["count"], 0)
            self.assertTrue(result["diagnostics"]["lines"])
            self.assertTrue(result["diagnostics"]["codes"])

    def test_fallback_matches_tree_sitter_on_parseable_corpus(self) -> None:
        if not DEFAULT_SOURCE.is_dir():
            self.skipTest(f"corpus not present: {DEFAULT_SOURCE}")
        files, _ = census.discover(DEFAULT_SOURCE.resolve())
        entries = []
        expected: dict[str, list[dict]] = {}
        for path in files:
            data = path.read_bytes()
            functions = expected_functions(path, data)
            if functions is None:
                continue
            relative = path.relative_to(DEFAULT_SOURCE.resolve()).as_posix()
            entries.append(
                {
                    "path": relative,
                    "fileName": path.name,
                    "text": data.decode("utf-8"),
                }
            )
            expected[relative] = functions
        response = run_fallback(entries)
        self.assertEqual(len(response["results"]), len(expected))
        function_total = 0
        for result in response["results"]:
            relative = result["path"]
            self.assertIs(result["ok"], True, relative)
            self.assertEqual(result["functions"], expected[relative], relative)
            function_total += len(result["functions"])
        self.assertEqual(len(expected), 2636)
        self.assertEqual(function_total, 2398)

    def test_census_resolves_fallback_with_provenance_and_rejects_negative_control(self) -> None:
        if not BINARY.is_file():
            self.skipTest(f"release binary not built: {BINARY}")
        with tempfile.TemporaryDirectory(prefix="graph-fallback-", dir="/tmp/opencode") as tmp:
            root = Path(tmp)
            source = root / "source"
            for module in ("mod-a", "mod-b", "negative"):
                (source / module / "hooks").mkdir(parents=True)
            fallback_source = (
                "export type * from './types.js'\n"
                "export const add = (\n"
                "  left: number,\n"
                "  right: number,\n"
                "): number => left + right\n"
            )
            tree_source = (
                "export const add = (\n"
                "  left: number,\n"
                "  right: number,\n"
                "): number => left + right\n"
            )
            (source / "mod-a" / "hooks" / "add.ts").write_text(
                fallback_source, encoding="utf-8"
            )
            (source / "mod-b" / "hooks" / "add.ts").write_text(
                tree_source, encoding="utf-8"
            )
            (source / "negative" / "hooks" / "broken.ts").write_text(
                "export type * from './types.js'\nexport function broken( {\n",
                encoding="utf-8",
            )
            report_path = root / "report.json"
            census_result = run_python(
                "census.py",
                "--source",
                str(source),
                "--output",
                str(report_path),
                "--binary",
                str(BINARY),
            )
            self.assertEqual(census_result.returncode, 0, census_result.stderr)
            check_result = run_python(
                "check.py", "--report", str(report_path), "--source", str(source)
            )
            self.assertEqual(check_result.returncode, 0, check_result.stderr)
            report = json.loads(report_path.read_text(encoding="utf-8"))
            by_path = {entry["path"]: entry for entry in report["files"]}
            self.assertEqual(by_path["mod-a/hooks/add.ts"]["status"], "parsed")
            self.assertEqual(
                by_path["mod-a/hooks/add.ts"]["parser"],
                "typescript-compiler-fallback",
            )
            self.assertEqual(by_path["mod-b/hooks/add.ts"]["parser"], "tree-sitter")
            self.assertEqual(by_path["negative/hooks/broken.ts"]["status"], "parse_failed")
            self.assertIsNone(by_path["negative/hooks/broken.ts"]["parser"])
            self.assertEqual(
                report["coverage"]["parsed_by_parser"],
                {"tree-sitter": 1, "typescript-compiler-fallback": 1},
            )
            self.assertEqual(len(report["parse_failures"]), 1)
            failure = report["parse_failures"][0]
            self.assertEqual(failure["path"], "negative/hooks/broken.ts")
            self.assertIs(failure["fallback_attempted"], True)
            self.assertEqual(failure["fallback_reason"], "typescript compiler parse error")
            self.assertGreater(failure["fallback_error_count"], 0)
            self.assertTrue(failure["fallback_error_lines"])
            self.assertTrue(failure["fallback_error_codes"])
            opportunity = report["opportunities"]["items"][0]
            self.assertEqual(opportunity["occurrence_count"], 2)
            self.assertEqual(
                {occurrence["parser"] for occurrence in opportunity["occurrences"]},
                {"tree-sitter", "typescript-compiler-fallback"},
            )


if __name__ == "__main__":
    unittest.main()
