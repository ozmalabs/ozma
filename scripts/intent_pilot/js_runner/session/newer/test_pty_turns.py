#!/usr/bin/env python3
"""Automated checks for the 1.0.63 interactive PTY multi-turn probe."""

from __future__ import annotations

import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import pty_turns  # noqa: E402


class ReplyFormatTests(unittest.TestCase):
    def test_synthetic_reply_has_requested_lines_and_marker(self):
        reply = pty_turns.synthetic_reply(7, 1000)
        self.assertIn("```ts\n", reply)
        self.assertIn("const record_7_999 = {name:\"sample\", count:12987};\n", reply)
        self.assertIn("```\nENDREPLY0007", reply)
        self.assertEqual(reply.count("\n"), 1002)


class SmallArmTests(unittest.TestCase):
    def run_arm(self, arm, tmp):
        output = Path(tmp) / f"{arm}.json"
        proc = subprocess.run(
            [
                sys.executable,
                str(HERE / "pty_turns.py"),
                "--arm",
                arm,
                "--turns",
                "1",
                "--lines",
                "3",
                "--settle",
                "0",
                "--checkpoint-every",
                "1",
                "--results-dir",
                str(Path(tmp)),
                "--output",
                str(output),
            ],
            capture_output=True,
            text=True,
            timeout=90,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
        report = json.loads(output.read_text())
        self.assertTrue(report["completed"])
        self.assertFalse(report["timed_out"])
        self.assertIsNone(report["failure"])
        self.assertEqual(report["turns_completed"], 1)
        self.assertEqual(report["visible_markers_checked"], 1)
        self.assertEqual(report["observed_output_markers"], 1)
        self.assertTrue(report["all_visible_markers_seen"])
        self.assertEqual(report["missing_markers"], [])
        self.assertEqual(report["missing_markers_after_compaction"], [])
        self.assertEqual(report["request_count_observed"], 1)
        self.assertTrue(report["request_count_ok"])
        self.assertEqual(report["counts_distinct"], {
            "provider_request_count": 1,
            "observed_output_marker_count": 1,
            "expected_provider_request_count": 1,
            "expected_output_marker_count": 1,
        })
        self.assertIn("compaction", report)
        self.assertFalse(report["compaction"]["detected"])
        self.assertEqual(report["rows"][0][1], "ENDREPLY0000")
        self.assertTrue(report["close"]["clean"])
        self.assertEqual(report["close"]["method"], "/exit")
        self.assertEqual(report["close"]["exit_status"], 0)
        self.assertIsNone(report["close"]["signal"])
        self.assertTrue(report["workspace"]["empty_at_start"])
        self.assertTrue(report["workspace"]["workdir_unchanged"])
        self.assertFalse(report["workspace"]["trusted_folder_persisted"])
        self.assertTrue(report["workspace"]["disposable_cleaned"])
        self.assertEqual(report["credentials"], {
            "github_token_env": False,
            "provider_api_key_env": False,
            "provider_bearer_token_env": False,
        })
        self.assertEqual(report["tool_grants"], [])
        self.assertEqual(report["network"]["interfaces"], ["lo"])
        self.assertEqual(report["network"]["external_connect"], "denied")
        return report

    def test_default_and_optimize_small_arms(self):
        base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
        with tempfile.TemporaryDirectory(prefix="ozma-pty-test-", dir=base) as tmp:
            default = self.run_arm("default", tmp)
            optimize = self.run_arm("optimize-for-size", tmp)
            self.assertEqual(default["node_options"], [])
            self.assertEqual(optimize["node_options"], ["--optimize-for-size"])
            text = json.dumps(optimize, sort_keys=True)
            for pattern in (r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME="):
                self.assertIsNone(re.search(pattern, text))


class StoredSmokeReportTests(unittest.TestCase):
    def test_smoke_report_is_complete_and_sanitized(self):
        path = HERE / "results" / "pty_smoke.json"
        if not path.exists():
            self.skipTest("smoke report not generated")
        report = json.loads(path.read_text())
        self.assertTrue(report["completed"])
        self.assertEqual(report["turns_completed"], 3)
        self.assertEqual(report["visible_markers_checked"], 3)
        self.assertEqual(report["request_count_observed"], 3)
        self.assertTrue(report["close"]["clean"])
        self.assertEqual(
            [row[1] for row in report["rows"]],
            ["ENDREPLY0000", "ENDREPLY0001", "ENDREPLY0002"],
        )
        text = path.read_text()
        for pattern in (r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME="):
            self.assertIsNone(re.search(pattern, text))


class StoredLongArmTimeoutTests(unittest.TestCase):
    def check_timeout_arm(self, slug, first_missing, requests, observed, missing_total):
        path = HERE / "results" / f"pty_{slug}.json"
        partial_path = HERE / "results" / f"pty_{slug}.partial.json"
        if not path.exists():
            self.skipTest(f"{slug} arm not generated")
        report = json.loads(path.read_text())
        partial = json.loads(partial_path.read_text())
        self.assertFalse(report["completed"])
        self.assertTrue(report["timed_out"])
        self.assertEqual(report["failure"], "marker_timeout")
        self.assertEqual(report["turns_completed"], observed)
        self.assertEqual(report["turns_requested"], 650)
        self.assertEqual(report["request_count_observed"], requests)
        self.assertEqual(report["observed_output_markers"], observed)
        counts = report["counts_distinct"]
        self.assertEqual(counts["provider_request_count"], requests)
        self.assertEqual(counts["observed_output_marker_count"], observed)
        self.assertEqual(counts["expected_provider_request_count"], 650)
        self.assertEqual(counts["expected_output_marker_count"], 650)
        self.assertEqual(counts["requests_without_observed_missing_marker"], 1)
        self.assertEqual(counts["missing_output_markers_total"], missing_total)
        self.assertEqual(report["first_missing_marker"], first_missing)
        self.assertIn(first_missing, report["missing_markers"])
        self.assertEqual(report["missing_marker_count"], missing_total)
        self.assertEqual(report["missing_markers_after_compaction"], [])
        self.assertFalse(report["compaction"]["detected"])
        self.assertEqual(partial["status"], "timed_out")
        self.assertEqual(len(partial["rows"]), len(report["rows"]))
        self.assertEqual(partial["checkpoints"], report["checkpoints"])
        self.assertTrue(report["partial_preserved_on_timeout"]["partial_file"])
        text = path.read_text() + partial_path.read_text()
        for pattern in (r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME="):
            self.assertIsNone(re.search(pattern, text))

    def test_default_timeout_report(self):
        self.check_timeout_arm("default", "ENDREPLY0525", 526, 525, 125)

    def test_optimize_timeout_report(self):
        self.check_timeout_arm(
            "optimize_for_size", "ENDREPLY0382", 383, 382, 268
        )


class NetworkIsolationTests(unittest.TestCase):
    def test_net_check_only(self):
        proc = subprocess.run(
            [sys.executable, str(HERE / "pty_turns.py"), "--net-check-only"],
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        policy = json.loads(proc.stdout)
        self.assertEqual(policy["interfaces"], ["lo"])
        self.assertFalse(policy["default_route_present"])
        self.assertEqual(policy["loopback_connect"], "allowed")
        self.assertEqual(policy["external_connect"], "denied")


if __name__ == "__main__":
    unittest.main(verbosity=2)
