#!/usr/bin/env python3
"""End-to-end tests for hook module closure resolution and report validation.

Run with the Ozagia interpreter so extract.py can import Ozagia's parser:

    ozagia/.venv/bin/python -m unittest discover -s . -p 'test_acquire.py' -v
"""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BINARY = HERE / "target" / "release" / "claude_bench_acquire_graph"
sys.path.insert(0, str(HERE))

import check


def write(root: Path, relative: str, text: str) -> None:
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


class AcquireGraphTests(unittest.TestCase):
    def setUp(self) -> None:
        if not BINARY.is_file():
            raise RuntimeError(
                f"missing release binary {BINARY}; run cargo build --release --offline"
            )
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        mods = self.root / "mods"

        write(
            mods,
            "diff/hooks/hooks.json",
            json.dumps({"modules": ["./register.ts"]}),
        )
        write(
            mods,
            "diff/hooks/register.ts",
            """import type { Host } from 'claude-code'
import { a } from './a'
import { widget } from './widget.js'
import './side'
import type { TypeOnly } from './type-only'
export * from './cycle-a.js'
export { type Only } from './type-only'
const host: Host | null = null
export function register() { return a() + widget() + (host ? 1 : 0) }
""",
        )
        shared = "export function shared(x: number) { return x + 1 }\n"
        write(
            mods,
            "diff/hooks/a.ts",
            "import { shared } from './shared-two'\n"
            + "export function a() { return shared(1) }\n"
            + shared,
        )
        write(
            mods,
            "diff/hooks/shared-two.ts",
            "import { b } from './cycle-b'\n" + shared + "export function b() { return 2 }\n",
        )
        write(
            mods,
            "diff/hooks/widget.tsx",
            "export function widget() { return <div>widget</div> as unknown as number }\n",
        )
        write(mods, "diff/hooks/side.ts", "export const side = 1\n")
        write(mods, "diff/hooks/type-only.ts", "export type TypeOnly = string\nexport type Only = number\n")
        write(
            mods,
            "diff/hooks/cycle-a.ts",
            "import { b } from './cycle-b.js'\nexport function cycleA() { return b() }\n",
        )
        write(
            mods,
            "diff/hooks/cycle-b.ts",
            "import { cycleA } from './cycle-a.js'\nexport function b() { return cycleA() ? 1 : 2 }\n",
        )
        # A type-only file must stay reachable in discovery but outside the closure.
        write(mods, "diff/hooks/unused.ts", "export const unused = 1\n")

        for policy in ("sec-default", "privacy", "hipaa-default"):
            write(
                mods,
                f"{policy}/hooks/hooks.json",
                json.dumps({"modules": ["./register.ts"]}),
            )
            write(
                mods,
                f"{policy}/hooks/register.ts",
                "export function register() { return 1 }\n",
            )
        write(
            mods,
            "mystery/hooks/hooks.json",
            json.dumps({"modules": ["./register.ts"]}),
        )
        write(
            mods,
            "mystery/hooks/register.ts",
            "export function register() { return 1 }\n",
        )
        write(
            mods,
            "telemetry/hooks/hooks.json",
            json.dumps({"modules": ["./register.ts"]}),
        )
        write(
            mods,
            "telemetry/hooks/register.ts",
            "const later = import('./extra')\nexport function register() { return later }\n",
        )
        write(mods, "telemetry/hooks/extra.ts", "export const extra = 1\n")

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

    def test_closure_cycles_resolution_shared_regions_and_eligibility(self) -> None:
        report = self.run_extractor()
        self.assertIsInstance(report["entries"], list)
        entries = {(e["mod"], e["entry"]): e for e in report["entries"]}
        diff = entries[("diff", "mods/diff/hooks/register.ts")]
        self.assertTrue(diff["eligible"])
        self.assertEqual(diff["reasons"], [])
        self.assertEqual(
            diff["files"],
            [
                "mods/diff/hooks/a.ts",
                "mods/diff/hooks/cycle-a.ts",
                "mods/diff/hooks/cycle-b.ts",
                "mods/diff/hooks/register.ts",
                "mods/diff/hooks/shared-two.ts",
                "mods/diff/hooks/side.ts",
                "mods/diff/hooks/widget.tsx",
            ],
        )
        self.assertNotIn("mods/diff/hooks/type-only.ts", diff["files"])
        self.assertNotIn("mods/diff/hooks/unused.ts", diff["files"])
        self.assertTrue(diff["entry"].endswith("register.ts"))
        self.assertTrue(any(c["kind"] == "mutual_cycle" for c in report["cycles"]))
        cycle = next(c for c in report["cycles"] if c["kind"] == "mutual_cycle")
        self.assertEqual(
            cycle["files"],
            ["mods/diff/hooks/cycle-a.ts", "mods/diff/hooks/cycle-b.ts"],
        )

        shared_groups = [
            group
            for group in report["shared_regions"]
            if {occ["path"] for occ in group["occurrences"]}
            == {"mods/diff/hooks/a.ts", "mods/diff/hooks/shared-two.ts"}
        ]
        self.assertEqual(len(shared_groups), 1)
        group = shared_groups[0]
        self.assertTrue(group["immutable"])
        self.assertTrue(group["exact"])
        self.assertEqual(group["occurrence_count"], 2)
        self.assertEqual(group["distinct_files"], 2)
        self.assertIn(group["id"], diff["shared_region_ids"])

        prov = {item["path"]: item for item in diff["provenance"]}
        self.assertEqual(prov["mods/diff/hooks/register.ts"]["role"], "entry")
        self.assertEqual(prov["mods/diff/hooks/a.ts"]["role"], "dependency")
        self.assertIn(group["id"], prov["mods/diff/hooks/a.ts"]["shared_region_ids"])
        top_files = {item["path"]: item for item in report["files"]}
        register_targets = {
            edge["target"] for edge in top_files["mods/diff/hooks/register.ts"]["imports"]
        }
        self.assertEqual(
            register_targets,
            {
                "mods/diff/hooks/a.ts",
                "mods/diff/hooks/widget.tsx",
                "mods/diff/hooks/side.ts",
                "mods/diff/hooks/cycle-a.ts",
            },
        )
        self.assertTrue(top_files["mods/diff/hooks/a.ts"]["closure"])
        self.assertEqual(
            top_files["mods/diff/hooks/a.ts"]["provenance"]["imported_by"],
            ["mods/diff/hooks/register.ts"],
        )
        self.assertFalse(top_files["mods/diff/hooks/type-only.ts"]["closure"])
        self.assertEqual(top_files["mods/diff/hooks/type-only.ts"]["provenance"]["entries"], [])

        for policy in ("sec-default", "privacy", "hipaa-default"):
            entry = entries[(policy, f"mods/{policy}/hooks/register.ts")]
            self.assertFalse(entry["eligible"])
            self.assertIn("policy_mod", entry["reasons"])
        mystery = entries[("mystery", "mods/mystery/hooks/register.ts")]
        self.assertFalse(mystery["eligible"])
        self.assertIn("unknown_mod", mystery["reasons"])
        telemetry = entries[("telemetry", "mods/telemetry/hooks/register.ts")]
        self.assertFalse(telemetry["eligible"])
        self.assertIn("effect_unsafe:dynamic_import", telemetry["reasons"])
        self.assertIn("mods/telemetry/hooks/extra.ts", telemetry["files"])

        result = check.validate(report, self.root)
        self.assertTrue(result["ok"])

    def test_check_rejects_tampered_report(self) -> None:
        report = self.run_extractor()
        self.assertTrue(check.validate(report, self.root)["ok"])
        tampered = json.loads(json.dumps(report))
        tampered["entries"][0]["eligible"] = not tampered["entries"][0]["eligible"]
        with self.assertRaises(ValueError):
            check.validate(tampered, self.root)
        tampered = json.loads(json.dumps(report))
        diff = next(e for e in tampered["entries"] if e["mod"] == "diff")
        diff["files"] = diff["files"][:-1]
        with self.assertRaises(ValueError):
            check.validate(tampered, self.root)
        tampered = json.loads(json.dumps(report))
        tampered["shared_regions"][0]["occurrences"][0]["start_byte"] += 1
        with self.assertRaises(ValueError):
            check.validate(tampered, self.root)
        tampered = json.loads(json.dumps(report))
        tampered["files"][0]["sha256"] = "0" * 64
        with self.assertRaises(ValueError):
            check.validate(tampered, self.root)


if __name__ == "__main__":
    unittest.main()
