#!/usr/bin/env python3
"""Unit, host self-test and report-invariant checks for F1/F7 attribution."""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(ROOT))

import run

BUN = run.DEFAULT_BUN
NODE = shutil.which("node")


class ReferenceTests(unittest.TestCase):
    def test_reply_shape_matches_terminal_fixture(self) -> None:
        self.assertEqual(run.make_prompt(3), "CTXMARK_0003 generate a sample")
        self.assertEqual(run.make_response(0, 3), "ENDREPLY0000")
        response = run.make_response(7, 3)
        self.assertTrue(response.startswith("```ts\n"))
        self.assertIn('const record_7_0 = {name:"sample", count:0};\n', response)
        self.assertIn('const record_7_2 = {name:"sample", count:26};\n', response)
        self.assertTrue(response.endswith("```\nENDREPLY0007"))

    def test_checkpoint_turns(self) -> None:
        self.assertEqual(
            run.checkpoint_turns(650, 100),
            [0, 100, 200, 300, 400, 500, 600, 650],
        )
        self.assertEqual(run.checkpoint_turns(5, 5), [0, 5])

    def test_small_reference_workload(self) -> None:
        checkpoints = run.checkpoint_turns(2, 1)
        reference = run.reference_workload(2, 4, checkpoints)
        self.assertEqual(reference["totals"]["code_blocks"], 2)
        self.assertEqual(reference["totals"]["code_lines"], 8)
        self.assertEqual(reference["checkpoint_turn_facts"]["0"]["response_lines"], 1)
        self.assertEqual(reference["checkpoint_turn_facts"]["1"]["response_lines"], 7)
        self.assertEqual(
            len(bytes.fromhex(reference["transcript_digest"])), 32
        )


class ReportInvariantTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.report_path = ROOT / "report.json"
        if not cls.report_path.is_file():
            raise unittest.SkipTest("report.json not generated yet")
        cls.report = json.loads(cls.report_path.read_text())
        params = cls.report["params"]
        cls.reference = run.reference_workload(
            params["turns"],
            params["lines"],
            run.checkpoint_turns(params["turns"], params["checkpoint_every"]),
        )

    def test_schema_environment_and_scope(self) -> None:
        report = self.report
        self.assertEqual(report["schema"], run.SCHEMA)
        self.assertEqual(report["params"]["turns"], 650)
        self.assertEqual(report["params"]["lines"], 1000)
        self.assertEqual(report["params"]["width"], 120)
        self.assertEqual(report["params"]["viewport"], 40)
        self.assertEqual(
            report["params"]["checkpoint_turns"],
            [0, 100, 200, 300, 400, 500, 600, 650],
        )
        env = report["environment"]
        self.assertTrue(env["node"]["version"].startswith("v20."))
        self.assertEqual(env["bun"]["version"], "1.5.0")
        self.assertEqual(env["host_flags"], ["--expose-gc"])
        self.assertIn("not installed Claude Code or GitHub Copilot", report["scope"]["kind"])

    def test_reference_matches_report(self) -> None:
        reference = self.reference
        self.assertEqual(reference["transcript_digest"], self.report["reference"]["transcript_digest"])
        self.assertEqual(reference["transcript_bytes"], self.report["reference"]["transcript_bytes"])
        self.assertEqual(reference["totals"], self.report["reference"]["totals"])
        self.assertEqual(reference["totals"]["response_bytes"], 33728412)
        self.assertEqual(reference["totals"]["code_blocks"], 650)
        self.assertEqual(reference["totals"]["code_lines"], 650000)

    def test_retention_cases_raw_samples_and_parity(self) -> None:
        report = self.report
        cases = report["retention"]["cases"]
        self.assertEqual(set(cases), {"node", "bun"})
        parity = report["retention"]["parity"]
        for key in (
            "all_runtimes_and_cases_present",
            "all_transcript_digests_equal",
            "all_transcript_bytes_equal",
            "matches_python_reference_digest",
            "matches_python_reference_bytes",
            "all_counts_match_reference",
            "complete_turn_chain",
            "all_final_viewport_digests_equal",
            "all_each_turn_verified",
            "all_full_cases_reconstruct_from_retained_state",
            "viewport_bounded_every_checkpoint",
        ):
            self.assertIs(parity[key], True, key)
        self.assertEqual(parity["total_turn_verifications"], 6510)
        self.assertEqual(
            parity["transcript_digests"], [self.reference["transcript_digest"]]
        )
        expected_turns = report["params"]["checkpoint_turns"]
        expected_final_heaps: dict[str, dict[str, float]] = {}
        for runtime in ("node", "bun"):
            self.assertEqual(set(cases[runtime]), set(run.CASES))
            for case in run.CASES:
                item = cases[runtime][case]
                self.assertEqual(item["turns_verified"], 651)
                self.assertEqual(item["transcript_digest"], self.reference["transcript_digest"])
                self.assertEqual(item["transcript_bytes"], self.reference["transcript_bytes"])
                self.assertEqual(item["totals"], self.reference["totals"])
                self.assertTrue(all(item["checks"].values()))
                samples = item["samples"]
                self.assertEqual([s["turn"] for s in samples], expected_turns)
                for sample in samples:
                    turn = sample["turn"]
                    facts = self.reference["checkpoint_turn_facts"][str(turn)]
                    for field in (
                        "response_digest",
                        "response_bytes",
                        "response_lines",
                        "code_blocks",
                        "code_lines",
                    ):
                        self.assertEqual(sample[field], facts[field], (runtime, case, turn, field))
                    memory = sample["memory"]
                    self.assertGreater(memory["heap_used_bytes"], 0)
                    self.assertGreater(memory["rss_bytes"], 0)
                    self.assertGreater(memory["smaps_rollup"]["rss_kib"], 0)
                    self.assertGreater(memory["smaps_rollup"]["pss_kib"], 0)
                    self.assertIn("raw_kib", memory["smaps_rollup"])
                    if case == "viewport_only":
                        self.assertLessEqual(sample["retained"]["ring_rows"], 40)
                    if case == "token_arrays":
                        self.assertEqual(
                            sample["retained"]["tokens"], turn * 1000 * 17
                        )
                expected_final_heaps.setdefault(case, {})[runtime] = samples[-1]["memory"]["heap_used_bytes"]
                if case in run.FULL_CASES:
                    self.assertEqual(item["reconstruction_mode"], "retained")
                    self.assertEqual(
                        item["reconstructed_transcript_digest"],
                        self.reference["transcript_digest"],
                    )
                else:
                    self.assertEqual(item["reconstruction_mode"], "streaming")
                    self.assertIsNone(item["reconstructed_transcript_digest"])
        for runtime in ("node", "bun"):
            self.assertLess(
                expected_final_heaps["viewport_only"][runtime],
                expected_final_heaps["raw_strings"][runtime],
            )
            self.assertLess(
                expected_final_heaps["raw_strings"][runtime],
                expected_final_heaps["layout_rows"][runtime],
            )
            self.assertLess(
                expected_final_heaps["layout_rows"][runtime],
                expected_final_heaps["token_arrays"][runtime],
            )

    def test_allocation_cells_verified(self) -> None:
        allocation = self.report["allocation"]
        cells = allocation["cells"]
        self.assertEqual(len(cells), len(run.BODIES) * len(run.ALLOC_REPS) * 2)
        self.assertTrue(allocation["parity"]["all_cells_verified"])
        self.assertTrue(
            allocation["parity"]["payload_digest_matches_across_reps_and_runtimes"]
        )
        seen = set()
        for cell in cells:
            self.assertTrue(cell["verified"])
            self.assertEqual(
                cell["reconstructed_payload_digest"], cell["payload_digest"]
            )
            self.assertGreater(cell["retained_amplification"], 0)
            for snapshot_key in (
                "baseline_after_gc",
                "peak_pre_gc",
                "retained_after_gc",
            ):
                snapshot = cell[snapshot_key]
                self.assertGreater(snapshot["heap_used_bytes"], 0)
                self.assertGreater(snapshot["rss_bytes"], 0)
                self.assertGreater(snapshot["smaps_rollup"]["pss_kib"], 0)
            seen.add((cell["runtime"]["runtime"], cell["body"], cell["rep"]))
        expected = {
            (runtime, body, rep)
            for runtime in ("node", "bun")
            for body in run.BODIES
            for rep in run.ALLOC_REPS
        }
        self.assertEqual(seen, expected)
        raw_index = self.report["raw_samples_index"]
        self.assertEqual(raw_index["retention_checkpoint_count"], 80)
        self.assertEqual(raw_index["allocation_cell_count"], 24)


class HostSelfTest(unittest.TestCase):
    def _run_self_test(self, binary: Path) -> None:
        command = [str(binary), "--expose-gc", str(run.HOST), "--mode", "self-test"]
        proc = subprocess.run(
            command,
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
            timeout=120,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        result = json.loads(proc.stdout)
        self.assertTrue(result["ok"])
        self.assertGreaterEqual(result["checks"], 40)

    def test_node_self_test(self) -> None:
        if NODE is None:
            self.skipTest("node not on PATH")
        self._run_self_test(Path(NODE))

    def test_bun_self_test(self) -> None:
        if not BUN.is_file():
            self.skipTest(f"pinned Bun missing: {BUN}")
        self._run_self_test(BUN)


if __name__ == "__main__":
    unittest.main()
