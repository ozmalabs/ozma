#!/usr/bin/env python3
"""Tests for the J12 100-turn trim scale/persistence repeat."""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPEAT = HERE.parent
sys.path.insert(0, str(REPEAT))
import repeat_diagnostic as rep  # noqa: E402

RESULTS = REPEAT / "results"
SENSITIVE_PATTERNS = (
    r"/tmp/",
    r"/home/",
    r"/applications/",
    r"Bearer\s",
    r"HOME=",
)
RAW_CONTENT_MARKERS = ("const record_", "const long_", 'name:"sample"')


def read_json(path: Path):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


class UnitTests(unittest.TestCase):
    def test_proc_faults_nonnegative(self):
        faults = rep.proc_faults(os.getpid())
        self.assertIsNotNone(faults)
        self.assertIsInstance(faults["minflt"], int)
        self.assertIsInstance(faults["majflt"], int)
        self.assertGreaterEqual(faults["minflt"], 0)
        self.assertGreaterEqual(faults["majflt"], 0)

    def test_sample_labels(self):
        labels = rep.sample_labels(90, 10)
        self.assertEqual(
            labels,
            ["before_idle", "after_2s", "after_action"]
            + [f"turn_{t}" for t in range(91, 101)],
        )
        self.assertEqual(len(rep.sample_labels(1, 2)), 5)

    def test_sequence_is_two_reversed_pairs(self):
        self.assertEqual(
            rep.FULL_SEQUENCE,
            [
                ("trim_only", 1),
                ("no_action", 1),
                ("no_action", 2),
                ("trim_only", 2),
            ],
        )
        self.assertNotIn("--expose-gc", rep.NODE_OPTIONS)
        self.assertNotIn("--expose-gc", rep.NODE_OPTIONS_REPORT)


class SmokeIntegrationTests(unittest.TestCase):
    def test_small_repeat_pair(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-repeat-test-", dir="/tmp/opencode"
        ) as tmp:
            proc = subprocess.run(
                [
                    sys.executable,
                    str(REPEAT / "repeat_diagnostic.py"),
                    "--smoke",
                    "--turns-before-idle",
                    "1",
                    "--post-turns",
                    "2",
                    "--lines",
                    "3",
                    "--settle",
                    "0",
                    "--idle-wait",
                    "0.15",
                    "--arm-limit",
                    "60",
                    "--results-dir",
                    tmp,
                ],
                capture_output=True,
                text=True,
                timeout=180,
                env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"},
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
            summary = read_json(Path(tmp) / "repeat_smoke_summary.json")
            self.assertTrue(summary["all_checks_ok"], summary["checks"])
            self.assertTrue(summary["forbidden_pattern_scan"]["clean"])
            self.assertTrue(summary["parity"]["rows_equal_across_all_trials"])
            self.assertEqual(len(summary["trial_summaries"]), 2)
            by_arm = {t["arm"]: t for t in summary["trial_summaries"]}
            self.assertEqual(set(by_arm), set(rep.ARMS))
            self.assertNotIn("--expose-gc", summary["design"]["node_options"])
            self.assertFalse(summary["design"]["forced_gc_configured"])
            for arm, trial in by_arm.items():
                self.assertTrue(trial["completed"], trial.get("failure"))
                self.assertEqual(trial["turns_completed"], 3)
                self.assertEqual(trial["observed_output_markers"], 3)
                self.assertEqual(trial["provider_request_count"], 3)
                self.assertEqual(trial["server_response_count"], 3)
                self.assertTrue(trial["close"]["clean"])
                self.assertEqual(trial["close"]["method"], "/exit")
                self.assertEqual(
                    [s["label"] for s in trial["samples"]],
                    ["before_idle", "after_2s", "after_action", "turn_2", "turn_3"],
                )
                for sample in trial["samples"]:
                    self.assertIn("tree", sample)
                    self.assertIn("app", sample)
                    self.assertIn("parent", sample)
                    for side in ("app", "parent"):
                        for key in (
                            "pss_anon_kib",
                            "pss_file_kib",
                            "pss_kib",
                            "rss_kib",
                            "minflt",
                            "majflt",
                        ):
                            self.assertGreaterEqual(
                                sample[side]["process"][key], 0
                            )
                        for key in rep.JS_NUMERIC_KEYS:
                            self.assertGreaterEqual(sample[side]["js"][key], 0)
                        for field in rep.MALLINFO_KEYS:
                            self.assertGreaterEqual(
                                sample[side]["js"]["mallinfo2"][field], 0
                            )
                self.assertEqual(
                    trial["app_gc_invoked_counts_by_label"]["after_2s"], 0
                )
                self.assertEqual(
                    trial["final_status"]["parent"]["gc_invoked_count"], 0
                )
                self.assertEqual(
                    trial["final_status"]["parent"]["trim_invoked_count"], 0
                )
                self.assertTrue(trial["workspace"]["disposable_cleaned"])
                if arm == "trim_only":
                    self.assertTrue(trial["trigger"]["trigger_file_written"])
                    self.assertEqual(trial["trigger"]["trim_invoked_count"], 1)
                    self.assertEqual(trial["trigger"]["gc_invoked_count"], 0)
                    self.assertGreaterEqual(
                        trial["trigger"]["trim_return_code"], 0
                    )
                    self.assertIsNotNone(trial["timings"]["trim_call_ms"])
                    self.assertIsNotNone(trial["timings"]["trim_wall_s"])
                    self.assertEqual(
                        trial["final_status"]["app"]["trim_invoked_count"], 1
                    )
                else:
                    self.assertFalse(trial["trigger"]["trigger_file_written"])
                    self.assertIsNone(trial["trigger"]["trim_return_code"])
                    self.assertEqual(
                        trial["final_status"]["app"]["trim_invoked_count"], 0
                    )
                self.assertEqual(
                    trial["final_status"]["app"]["gc_invoked_count"], 0
                )
            serialized = json.dumps(summary, sort_keys=True)
            for pattern in SENSITIVE_PATTERNS:
                self.assertIsNone(re.search(pattern, serialized))
            for marker in RAW_CONTENT_MARKERS:
                self.assertNotIn(marker, serialized)


class StoredResultsTests(unittest.TestCase):
    def assert_sanitized(self, path: Path) -> None:
        self.assertLess(path.stat().st_size, 8 * 1024 * 1024, path.name)
        text = path.read_text(encoding="utf-8")
        for pattern in SENSITIVE_PATTERNS:
            self.assertIsNone(re.search(pattern, text), f"{path.name}: {pattern}")
        for marker in RAW_CONTENT_MARKERS:
            self.assertNotIn(marker, text, path.name)

    def test_stored_repeat_smoke_if_present(self):
        path = RESULTS / "repeat_smoke_summary.json"
        if not path.exists():
            self.skipTest("stored repeat smoke summary not generated")
        self.assert_sanitized(path)
        summary = read_json(path)
        self.assertTrue(summary["all_checks_ok"], summary["checks"])
        self.assertEqual(summary["mode"], "smoke")
        self.assertEqual(len(summary["trial_summaries"]), 2)
        for trial_path in sorted(
            (RESULTS / "repeat_smoke_trials").glob("*.json")
        ):
            self.assert_sanitized(trial_path)

    def test_stored_repeat_full_if_present(self):
        path = RESULTS / "repeat_summary.json"
        if not path.exists():
            self.skipTest("stored repeat full summary not generated")
        self.assert_sanitized(path)
        summary = read_json(path)
        self.assertTrue(summary["all_checks_ok"], summary["checks"])
        self.assertEqual(summary["mode"], "full")
        self.assertEqual(summary["design"]["arms"], list(rep.ARMS))
        self.assertEqual(summary["design"]["turns_before_idle"], 90)
        self.assertEqual(summary["design"]["post_turns"], 10)
        self.assertEqual(summary["design"]["total_turns"], 100)
        self.assertEqual(summary["design"]["lines_per_response"], 1000)
        self.assertEqual(summary["design"]["idle_wait_s"], 2.0)
        self.assertEqual(
            [(x["arm"], x["pass"]) for x in summary["design"]["sequence"]],
            rep.FULL_SEQUENCE,
        )
        self.assertEqual(
            summary["design"]["sample_labels"],
            rep.sample_labels(90, 10),
        )
        self.assertNotIn("--expose-gc", summary["design"]["node_options"])
        self.assertFalse(summary["design"]["forced_gc_configured"])
        self.assertEqual(len(summary["trial_summaries"]), 4)
        self.assertTrue(summary["checks"]["all_no_forced_gc"])
        self.assertTrue(summary["checks"]["parity_rows_requests_responses_bytes"])
        self.assertTrue(summary["checks"]["all_100_markers_verified"])
        self.assertTrue(summary["checks"]["all_clean_exit"])
        self.assertTrue(summary["checks"]["package_and_engine_unchanged"])
        self.assertTrue(summary["checks"]["all_addon_glibc_available_and_matched"])
        self.assertFalse(summary["claim_of_benefit"])
        self.assertFalse(summary["performance_claims"])
        self.assertTrue(summary["no_tuning_or_additional_experiments"])
        self.assertTrue(summary["parity"]["rows_equal_across_all_trials"])
        self.assertEqual(len(summary["parity"]["provider_request_totals"]), 1)
        self.assertEqual(len(summary["parity"]["server_response_totals"]), 1)
        for trial in summary["trial_summaries"]:
            self.assertTrue(trial["completed"], trial.get("failure"))
            self.assertEqual(trial["turns_requested"], 100)
            self.assertEqual(trial["turns_completed"], 100)
            self.assertEqual(trial["observed_output_markers"], 100)
            self.assertGreaterEqual(trial["provider_request_count"], 100)
            self.assertEqual(
                trial["provider_request_count"], trial["server_response_count"]
            )
            self.assertTrue(trial["close"]["clean"])
            self.assertEqual(trial["close"]["method"], "/exit")
            self.assertEqual(
                [s["label"] for s in trial["samples"]],
                rep.sample_labels(90, 10),
            )
            self.assertEqual(
                trial["app_gc_invoked_counts_by_label"]["after_2s"], 0
            )
            self.assertEqual(
                trial["final_status"]["app"]["gc_invoked_count"], 0
            )
            self.assertEqual(
                trial["final_status"]["parent"]["gc_invoked_count"], 0
            )
            self.assertEqual(
                trial["final_status"]["parent"]["trim_invoked_count"], 0
            )
            if trial["arm"] == "trim_only":
                self.assertTrue(trial["trigger"]["trigger_file_written"])
                self.assertEqual(trial["trigger"]["trim_invoked_count"], 1)
                self.assertEqual(trial["trigger"]["gc_invoked_count"], 0)
                self.assertGreaterEqual(trial["trigger"]["trim_return_code"], 0)
                self.assertIsNotNone(trial["timings"]["trim_call_ms"])
                self.assertIsNotNone(trial["timings"]["trim_wall_s"])
                self.assertEqual(
                    trial["trigger"]["trigger_written_after_turn_number"], 90
                )
                self.assertEqual(
                    trial["trigger"]["trigger_before_turn_number"], 91
                )
                self.assertEqual(
                    trial["app_trim_invoked_counts_by_label"]["after_2s"], 0
                )
                self.assertEqual(
                    trial["app_trim_invoked_counts_by_label"]["after_action"], 1
                )
                self.assertEqual(
                    trial["app_trim_invoked_counts_by_label"]["turn_100"], 1
                )
                self.assertEqual(
                    trial["final_status"]["app"]["trim_invoked_count"], 1
                )
            else:
                self.assertFalse(trial["trigger"]["trigger_file_written"])
                self.assertIsNone(trial["trigger"]["trim_return_code"])
                self.assertEqual(
                    trial["final_status"]["app"]["trim_invoked_count"], 0
                )
            self.assertTrue(trial["workspace"]["disposable_cleaned"])
        self.assertIn("pass_1", summary["matched_pairs_trim_vs_no_action"])
        self.assertIn("pass_2", summary["matched_pairs_trim_vs_no_action"])
        for pass_name in ("pass_1", "pass_2"):
            pair = summary["matched_pairs_trim_vs_no_action"][pass_name]
            self.assertTrue(pair["available"])
            self.assertIn("persistence", pair)
            self.assertIn("refaults", pair)
            series = pair["series_after_action_and_turns"]
            for label in ["after_action"] + [f"turn_{t}" for t in range(91, 101)]:
                self.assertIn(label, series)
                self.assertIn("app_pss_anon_trim_minus_control_kib", series[label])
                self.assertIn("tree_pss_anon_trim_minus_control_kib", series[label])
        for trial_path in sorted(
            (RESULTS / "repeat_trials").glob("*.json")
        ):
            self.assert_sanitized(trial_path)
            report = read_json(trial_path)
            self.assertTrue(report["completed"], report.get("failure"))
            self.assertEqual(len(report["rows"]), 100)
            self.assertEqual(len(report["samples"]), 13)


if __name__ == "__main__":
    unittest.main(verbosity=2)
