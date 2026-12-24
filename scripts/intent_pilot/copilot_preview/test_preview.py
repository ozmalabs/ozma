#!/usr/bin/python3
"""Fast tests for the Copilot preview runner's compacting and continuity checks."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import run_pairs  # noqa: E402


def make_raw(turns=3, marker_base=0, peak_add=0):
    rows = []
    for turn in range(turns + 1):
        rows.append(
            {
                "turn": turn,
                "markers": marker_base + turn + 1,
                "bytes": 100 + turn,
                "response_bytes": 12 + turn,
                "processes": 1,
                "Pss": 1000 + turn * 10 + peak_add,
                "Pss_Anon": 500 + turn * 5 + peak_add,
                "Pss_File": 500 + turn * 5,
                "Rss": 1100 + turn * 10 + peak_add,
            }
        )
    return {
        "host": "copilot",
        "no_stream": False,
        "rows": rows,
        "idle_10s": {
            "processes": 1,
            "Pss": 900 + peak_add,
            "Pss_Anon": 400 + peak_add,
            "Pss_File": 500,
            "Rss": 1000 + peak_add,
        },
        "lines": 1000,
        "settle": 0.12,
        "terminal": [40, 120],
    }


def make_trial(pair, order, arm, wall, peak_add=0, marker_base=0):
    raw = make_raw(marker_base=marker_base, peak_add=peak_add)
    return run_pairs.compact_trial(
        raw,
        pair=pair,
        order=order,
        arm=arm,
        wall_s=wall,
        raw_sha256="0" * 64,
        turns=3,
        lines=1000,
        settle=0.12,
    )


class PreviewRunnerTests(unittest.TestCase):
    def test_compact_keeps_exact_marker_and_memory_summary(self):
        trial = make_trial(1, "AB", "policy", 12.3456, peak_add=7)
        self.assertEqual(trial["marker_counts"], [1, 2, 3, 4])
        self.assertEqual(trial["response_bytes"], [12, 13, 14, 15])
        self.assertEqual(trial["wall_s"], 12.346)
        self.assertEqual(trial["peak"]["Pss"], 1037)
        self.assertEqual(trial["peak_turn"]["Pss"], 3)
        self.assertEqual(trial["idle_10s"]["Pss"], 907)
        self.assertEqual(trial["end_markers_matched"], 4)

    def test_analysis_requires_matching_markers_and_reports_deltas(self):
        trials = [
            make_trial(1, "AB", "stock", 10.0, peak_add=0),
            make_trial(1, "AB", "policy", 12.0, peak_add=-100),
            make_trial(2, "BA", "policy", 11.0, peak_add=-100),
            make_trial(2, "BA", "stock", 9.0, peak_add=0),
        ]
        analysis = run_pairs.analyze_trials(trials)
        continuity = analysis["continuity"]
        self.assertTrue(continuity["all_end_markers_matched"])
        self.assertTrue(continuity["request_marker_counts_equal_across_all_trials"])
        self.assertEqual(continuity["request_marker_counts"], [1, 2, 3, 4])
        self.assertTrue(continuity["first_end_marker"] == "ENDREPLY0000")
        self.assertEqual(continuity["last_end_marker"], "ENDREPLY0003")
        self.assertEqual(analysis["medians"]["stock"]["wall_s"], 9.5)
        self.assertEqual(analysis["medians"]["policy"]["wall_s"], 11.5)
        self.assertEqual(analysis["pairs"][0]["wall_s"]["delta"], 2.0)
        self.assertEqual(analysis["pairs"][0]["wall_s"]["pct"], 20.0)
        self.assertEqual(analysis["pairs"][0]["peak"]["Pss"]["delta"], -100)
        self.assertTrue(analysis["pairs"][0]["marker_counts_equal"])
        self.assertTrue(analysis["pairs"][1]["marker_counts_equal"])

    def test_analysis_rejects_marker_drift(self):
        trials = [
            make_trial(1, "AB", "stock", 10.0),
            make_trial(1, "AB", "policy", 10.0, marker_base=1),
        ]
        with self.assertRaisesRegex(ValueError, "marker continuity drift"):
            run_pairs.analyze_trials(trials)

    def test_validate_rejects_missing_turn_and_bad_idle(self):
        raw = make_raw(turns=2)
        raw["rows"][0]["Pss"] = -1
        with self.assertRaisesRegex(ValueError, "invalid Pss"):
            run_pairs.validate_raw(raw, turns=2, lines=1000, settle=0.12)
        raw = make_raw(turns=2)
        raw["idle_10s"].pop("Rss")
        with self.assertRaisesRegex(ValueError, "invalid idle Rss"):
            run_pairs.validate_raw(raw, turns=2, lines=1000, settle=0.12)

    def test_pinned_binary_and_wrapper_are_configured(self):
        self.assertEqual(
            run_pairs.POLICY_ENV, "COPILOT_PREVIEW_ALLOCATOR_POLICY"
        )
        self.assertEqual(run_pairs.POLICY_MALLOC["MALLOC_ARENA_MAX"], "2")
        self.assertEqual(
            run_pairs.POLICY_MALLOC["MALLOC_TRIM_THRESHOLD_"], "131072"
        )
        self.assertIn(
            "COPILOT_PREVIEW_ALLOCATOR_POLICY=disposable",
            (HERE / "policy-wrapper.sh").read_text(),
        )
        self.assertIn("exec", (HERE / "policy-wrapper.sh").read_text())


if __name__ == "__main__":
    unittest.main()
