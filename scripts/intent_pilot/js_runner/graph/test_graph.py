#!/usr/bin/env python3
"""Tests for the offline Copilot JS graph extractor, aggregator and validator.

Run with the Ozagia interpreter so extract.py can import the parser:

    ozagia/.venv/bin/python -m unittest discover -s . -p 'test_graph.py' -v
"""

from __future__ import annotations

import copy
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BINARY = HERE / "target" / "release" / "copilot_js_graph"
REPORT = HERE / "report.json"
ACTUAL_SOURCE = Path("/tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot")
sys.path.insert(0, str(HERE))

import check


def write(root: Path, relative: str, content: str) -> None:
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")


class GraphTests(unittest.TestCase):
    def setUp(self) -> None:
        if not BINARY.is_file():
            raise RuntimeError(
                f"missing release binary {BINARY}; run cargo build --release --offline"
            )
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        write(
            self.root,
            "package.json",
            json.dumps(
                {
                    "name": "synthetic-app",
                    "version": "1.2.3",
                    "type": "module",
                    "bin": {"demo": "./index.js"},
                    "exports": {
                        "./sdk": {
                            "types": "./sdk/index.d.ts",
                            "import": "./sdk/index.js",
                        }
                    },
                }
            ),
        )
        write(
            self.root,
            "index.js",
            "// UNIQUE_SOURCE_SENTINEL\n"
            "import { value } from './lib/a.js';\n"
            "import { cycleA } from './lib/cycle-a.js';\n"
            "export const result = value + cycleA();\n",
        )
        write(
            self.root,
            "lib/a.js",
            "import { edge } from './edge.mjs';\nexport const value = edge + 1;\n",
        )
        write(self.root, "lib/edge.mjs", "export const edge = 40;\n")
        write(
            self.root,
            "lib/cycle-a.js",
            "import { cycleB } from './cycle-b.js';\n"
            "export function cycleA() { return cycleB(); }\n",
        )
        write(
            self.root,
            "lib/cycle-b.js",
            "import { cycleA } from './cycle-a.js';\n"
            "export function cycleB() { return cycleA() ? 1 : 2; }\n",
        )
        write(self.root, "sdk/index.js", "export const sdk = true;\n")
        write(
            self.root,
            "worker/worker.js",
            "import { parentPort } from 'node:worker_threads';\n"
            "parentPort.postMessage(1);\n",
        )
        write(
            self.root,
            "addon-loader.js",
            "const addon = require('./native.node');\nmodule.exports = addon;\n",
        )
        write(
            self.root,
            "dynamic.js",
            "export async function load(name) {\n"
            "  const mod = await import(name);\n"
            "  const req = require(name);\n"
            "  const x = eval('1');\n"
            "  const F = new Function('return 1')();\n"
            "  const w = new Worker('x');\n"
            "  const wasm = WebAssembly;\n"
            "  return [mod, req, x, F, w, wasm];\n"
            "}\n",
        )
        write(
            self.root,
            "external.js",
            "import missing from './missing.js';\n"
            "import pkg from 'not-installed-package';\n"
            "export default missing + pkg;\n",
        )
        write(self.root, "bad-syntax.js", "export const = ;\n")
        (self.root / "invalid-utf8.js").write_bytes(b"\xff\xfe\x00")
        write(
            self.root,
            "native-api.js",
            "import fs from 'node:fs';\n"
            "import { exec } from 'child_process';\n"
            "export const n = process.version + fs + exec + typeof Buffer + __dirname;\n",
        )
        write(
            self.root,
            "boundaries.js",
            "export const sharpName = 'sharp';\n"
            "export const wasmName = 'tree-sitter.wasm';\n"
            "export const workerPath = 'worker/runner.js';\n"
            "export const addonPath = './x.node';\n",
        )
        self.report_path = self.root / "report.json"

    def tearDown(self) -> None:
        self.temp.cleanup()

    def run_extractor(self) -> dict:
        process = subprocess.run(
            [
                sys.executable,
                str(HERE / "extract.py"),
                "--source",
                str(self.root),
                "--output",
                str(self.report_path),
                "--binary",
                str(BINARY),
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(process.returncode, 0, process.stderr)
        return json.loads(self.report_path.read_text(encoding="utf-8"))

    def test_synthetic_inventory_closures_boundaries_and_eligibility(self) -> None:
        report = self.run_extractor()
        summary = check.validate(report, self.root, binary=BINARY)
        self.assertEqual(summary["files"], 14)
        self.assertGreaterEqual(summary["resolved_edges"], 4)

        files = {item["path"]: item for item in report["files"]}
        entries = {(item["kind"], item["path"]): item for item in report["entries"]}
        self.assertEqual(
            set(entries),
            {
                ("bin", "index.js"),
                ("sdk", "sdk/index.js"),
                ("worker", "worker/worker.js"),
            },
        )

        # Pure JS closure, including the .mjs extension and mutual cycle.
        self.assertEqual(
            files["index.js"]["eligibility"]["closure"],
            [
                "index.js",
                "lib/a.js",
                "lib/cycle-a.js",
                "lib/cycle-b.js",
                "lib/edge.mjs",
            ],
        )
        self.assertTrue(files["index.js"]["eligibility"]["eligible"])
        self.assertTrue(files["lib/a.js"]["eligibility"]["eligible"])
        self.assertTrue(entries[("bin", "index.js")]["eligible"])
        self.assertTrue(entries[("sdk", "sdk/index.js")]["eligible"])
        self.assertEqual(files["lib/edge.mjs"]["parser_suffix_used"], ".js")
        self.assertEqual(files["lib/edge.mjs"]["parse"]["status"], "ok")

        # Worker entry boundary and Node API requirement.
        worker = entries[("worker", "worker/worker.js")]
        self.assertFalse(worker["eligible"])
        self.assertIn("worker_boundary", worker["reasons"])
        self.assertIn("node_api_dependency", worker["reasons"])
        self.assertIn(
            "worker_threads", files["worker/worker.js"]["node_apis"]["builtins"]
        )
        self.assertEqual(
            report["boundaries"]["worker"]["worker_entry_files"],
            ["worker/worker.js"],
        )

        # Native addon, dynamic loading/effects, unresolved and external edges.
        self.assertIn(
            "addon_boundary", files["addon-loader.js"]["eligibility"]["reasons"]
        )
        dynamic_reasons = set(files["dynamic.js"]["eligibility"]["reasons"])
        for reason in (
            "dynamic_import",
            "dynamic_require",
            "eval_call",
            "function_constructor",
            "worker_boundary",
            "wasm_boundary",
            "node_api_dependency",
        ):
            self.assertIn(reason, dynamic_reasons)
        self.assertIn(
            "unresolved_import", files["external.js"]["eligibility"]["reasons"]
        )
        self.assertIn(
            "external_dependency", files["external.js"]["eligibility"]["reasons"]
        )
        self.assertIn("parse_errors", files["bad-syntax.js"]["eligibility"]["reasons"])
        self.assertGreater(files["bad-syntax.js"]["parse"]["error_nodes"], 0)
        self.assertIn(
            "invalid_utf8", files["invalid-utf8.js"]["eligibility"]["reasons"]
        )
        self.assertEqual(files["invalid-utf8.js"]["parse"]["status"], "invalid_utf8")
        self.assertIn(
            "node_api_dependency", files["native-api.js"]["eligibility"]["reasons"]
        )
        self.assertIn("fs", files["native-api.js"]["node_apis"]["builtins"])
        self.assertIn("child_process", files["native-api.js"]["node_apis"]["builtins"])
        self.assertIn(
            "addon_boundary", files["boundaries.js"]["eligibility"]["reasons"]
        )
        self.assertIn("wasm_boundary", files["boundaries.js"]["eligibility"]["reasons"])
        self.assertIn(
            "worker_boundary", files["boundaries.js"]["eligibility"]["reasons"]
        )

        # Coverage and cycles.
        self.assertEqual(report["coverage"]["js_files_discovered"], 14)
        self.assertEqual(report["coverage"]["js_files_parsed"], 13)
        self.assertEqual(report["coverage"]["js_files_parse_exceptions"], 1)
        self.assertEqual(report["coverage"]["js_files_tree_errors"], 1)
        self.assertEqual(report["coverage"]["js_files_clean_trees"], 12)
        self.assertEqual(len(report["graph"]["cycles"]), 1)
        self.assertEqual(
            report["graph"]["cycles"][0]["files"],
            ["lib/cycle-a.js", "lib/cycle-b.js"],
        )
        self.assertNotIn("UNIQUE_SOURCE_SENTINEL", self.report_path.read_text())

    def test_validator_rejects_hash_eligibility_source_key_and_entry_drift(
        self,
    ) -> None:
        report = self.run_extractor()
        check.validate(report, self.root, binary=BINARY)

        tampered = copy.deepcopy(report)
        tampered["files"][0]["sha256"] = "0" * 64
        with self.assertRaises(ValueError):
            check.validate(tampered, self.root, binary=BINARY)

        tampered = copy.deepcopy(report)
        tampered["files"][0]["snippet"] = "nope"
        with self.assertRaises(ValueError):
            check.validate(tampered, self.root, binary=BINARY)

        tampered = copy.deepcopy(report)
        for item in tampered["files"]:
            if item["path"] == "index.js":
                item["eligibility"]["eligible"] = False
        with self.assertRaises(ValueError):
            check.validate(tampered, self.root, binary=BINARY)

        tampered = copy.deepcopy(report)
        tampered["entries"].pop()
        with self.assertRaises(ValueError):
            check.validate(tampered, self.root, binary=BINARY)

    @unittest.skipUnless(
        REPORT.is_file() and ACTUAL_SOURCE.is_dir(),
        "actual pinned report/source not present",
    )
    def test_actual_copilot_report_is_pinned_and_valid(self) -> None:
        report = json.loads(REPORT.read_text(encoding="utf-8"))
        summary = check.validate(report, ACTUAL_SOURCE, binary=BINARY)
        self.assertEqual(summary["files"], 16)
        self.assertEqual(summary["bytes"], 25_286_481)
        self.assertEqual(summary["parsed"], 16)
        self.assertEqual(summary["parse_exception_files"], 0)
        self.assertEqual(summary["tree_error_files"], 2)
        self.assertEqual(summary["clean_tree_files"], 14)
        self.assertEqual(summary["entries"], 3)
        self.assertEqual(summary["eligible_files"], 0)
        self.assertEqual(summary["eligible_entries"], 0)
        self.assertEqual(summary["assets"], 42)
        self.assertEqual(report["summary"]["error_nodes"], 11)
        self.assertEqual(report["summary"]["missing_nodes"], 0)
        pinned = {
            "index.js": (
                "8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf",
                14_473_730,
            ),
            "sdk/index.js": (
                "3063b6af2aab8435861ae5ddd328761af00a5705fc504432841442e9027b6b5f",
                10_303_872,
            ),
            "worker/conoutSocketWorker.js": (
                "150805e5228a6cfe4dca5ebe32008033cf467c71e2d34f3d7d71c669e773ff0d",
                1_935,
            ),
        }
        files = {item["path"]: item for item in report["files"]}
        for path, (digest, size) in pinned.items():
            self.assertEqual(files[path]["sha256"], digest)
            self.assertEqual(files[path]["bytes"], size)
        self.assertEqual(
            {item["path"] for item in report["entries"]},
            {"index.js", "sdk/index.js", "worker/conoutSocketWorker.js"},
        )
        self.assertEqual(
            report["boundaries"]["worker"]["worker_entry_files"],
            ["worker/conoutSocketWorker.js"],
        )
        self.assertEqual(
            report["boundaries"]["worker"]["worker_script_references"],
            [
                {
                    "path": "index.js",
                    "value": "worker/conoutSocketWorker.js",
                    "count": 1,
                },
                {
                    "path": "sdk/index.js",
                    "value": "worker/conoutSocketWorker.js",
                    "count": 1,
                },
            ],
        )
        self.assertEqual(
            report["boundaries"]["addon"]["asset_counts_by_kind"],
            {
                "external_binary": 6,
                "native_addon": 22,
                "native_executable": 6,
                "native_library": 4,
                "wasm": 4,
            },
        )


if __name__ == "__main__":
    unittest.main()
