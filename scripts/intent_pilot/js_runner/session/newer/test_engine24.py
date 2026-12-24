#!/usr/bin/env python3
"""Small tests for the embedded Node24 + original npm-loader.js PTY arms."""

from __future__ import annotations

import hashlib
import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import pty_engine24  # noqa: E402

ORIGINAL_REPORTS = {
    "pty_default.json": "444f59f14e9aade5fdb3f3f525964b3633a5dbd1bcb54e3a16e69d9313e03f81",
    "pty_default.partial.json": "e2fa1ff67793ab492299586b8b8581d45c73524c79a6aa798ecb30c492111d6c",
    "pty_optimize_for_size.json": "5a185c48753d65a1fb9f465fab29d09c55a914e684b0a7078b1758c24912a931",
    "pty_optimize_for_size.partial.json": "420539190022777ee8b32b407c929c955f0722b6df84d13b19348defc724c4dc",
    "pty_smoke.json": "e4d93f1b91b878c7cc9707c82c9e9f7c89ee42df59e7dd55d72509ea2ec109bb",
    "pty_turns.json": "000e73796a3cacbfc0c6c022dce06a01716b2ae7c81658a5f7368871b32b3eea",
    "session.json": "c0f39b4c70e94475ea3aad4ea3517a6c90e24e40303b3eb086907dc3fdfe3a58",
}


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


class ReplyAndChangeTests(unittest.TestCase):
    def test_synthetic_reply_lines_and_marker(self):
        reply = pty_engine24.synthetic_reply(12, 1000)
        self.assertIn('const record_12_999 = {name:"sample", count:12987};', reply)
        self.assertTrue(reply.endswith("ENDREPLY0012"))
        self.assertEqual(reply.count("\n"), 1002)

    def test_request_bytes_change_detects_drop(self):
        change = pty_engine24.request_bytes_change(
            [(0, 100), (1, 250), (2, 80), (3, 90)]
        )
        self.assertFalse(change["request_bytes_monotonic_non_decreasing"])
        self.assertEqual(change["max_request_bytes_drop"], 170)
        self.assertEqual(len(change["request_bytes_drop_events"]), 1)
        self.assertEqual(change["request_bytes_drop_events"][0]["turn"], 2)


class SmallArmTests(unittest.TestCase):
    def run_arm(self, arm: str, tmp: str) -> dict:
        output = Path(tmp) / f"{arm}.json"
        proc = subprocess.run(
            [
                sys.executable,
                str(HERE / "pty_engine24.py"),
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
                tmp,
                "--output",
                str(output),
            ],
            capture_output=True,
            text=True,
            timeout=120,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
        report = json.loads(output.read_text())
        self.assertTrue(report["completed"])
        self.assertFalse(report["timed_out"])
        self.assertIsNone(report["failure"])
        self.assertEqual(report["turns_completed"], 1)
        self.assertEqual(report["observed_output_markers"], 1)
        self.assertEqual(report["missing_markers"], [])
        counts = report["counts_distinct"]
        self.assertEqual(counts["provider_request_count"], 1)
        self.assertEqual(counts["server_response_count"], 1)
        self.assertEqual(counts["observed_output_marker_count"], 1)
        self.assertTrue(counts["request_count_ok"])
        self.assertTrue(counts["response_count_ok"])
        self.assertTrue(counts["output_marker_count_ok"])
        self.assertEqual(report["close"]["method"], "/exit")
        self.assertTrue(report["close"]["clean"])
        self.assertEqual(report["close"]["exit_status"], 0)
        self.assertIsNone(report["close"]["signal"])
        self.assertEqual(report["max_prompt_tokens_env"], 1_000_000)
        self.assertEqual(report["tool_grants"], [])
        self.assertEqual(report["credentials"], {
            "github_token_env": False,
            "provider_api_key_env": False,
            "provider_bearer_token_env": False,
        })
        self.assertEqual(report["network"]["interfaces"], ["lo"])
        self.assertEqual(report["network"]["external_connect"], "denied")
        self.assertTrue(report["workspace"]["disposable_cleaned"])
        self.assertTrue(report["workspace"]["workdir_unchanged"])
        self.assertFalse(report["workspace"]["trusted_folder_persisted"])
        self.assertIn("compaction", report)
        self.assertIn("request_response_evidence", report)
        text = json.dumps(report, sort_keys=True)
        for pattern in (r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME="):
            self.assertIsNone(re.search(pattern, text))
        return report

    def test_default_and_optimize_small_arms(self):
        with tempfile.TemporaryDirectory(
            prefix="engine24-test-", dir="/tmp/opencode"
        ) as tmp:
            default = self.run_arm("loader_default", tmp)
            optimize = self.run_arm("loader_optimize", tmp)
            self.assertEqual(default["node_options"], [])
            self.assertEqual(optimize["node_options"], ["--optimize-for-size"])
            self.assertEqual(default["engine_runtime_version"], "v24.22.1")


class NetworkIsolationTests(unittest.TestCase):
    def test_net_check_only(self):
        proc = subprocess.run(
            [sys.executable, str(HERE / "pty_engine24.py"), "--net-check-only"],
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


class OriginalReportsTests(unittest.TestCase):
    def test_original_time_limited_reports_unchanged(self):
        results = HERE / "results"
        for name, expected in ORIGINAL_REPORTS.items():
            path = results / name
            if not path.exists():
                self.skipTest(f"missing original report: {name}")
            self.assertEqual(sha256_file(path), expected, name)


class StoredEngine24ResultsTests(unittest.TestCase):
    def test_stored_arms_if_present(self):
        results = HERE / "results"
        for arm in ("loader_default", "loader_optimize"):
            path = results / f"engine24_{arm}.json"
            if not path.exists():
                self.skipTest(f"{arm} not yet generated")
            report = json.loads(path.read_text())
            summary = json.loads((results / "engine24_summary.json").read_text())
            self.assertEqual(report["engine_runtime_version"], "v24.22.1")
            self.assertEqual(report["entry"], "original npm-loader.js (falls back to official index.js)")
            if report.get("completed"):
                self.assertEqual(report["turns_requested"], 100)
                self.assertEqual(report["turns_completed"], 100)
                self.assertEqual(report["observed_output_markers"], 100)
                self.assertEqual(report["missing_markers"], [])
                counts = report["counts_distinct"]
                self.assertEqual(counts["turn_completion_request_count"], 100)
                self.assertEqual(counts["matched_completion_response_count"], 100)
                self.assertEqual(counts["extra_provider_request_count"], 1)
                self.assertEqual(counts["provider_request_count"], 101)
                self.assertEqual(counts["server_response_count"], 101)
                self.assertEqual(counts["observed_output_marker_count"], 100)
                self.assertEqual(counts["provider_requests_without_completed_output"], 0)
                self.assertTrue(counts["request_count_ok"])
                self.assertTrue(counts["response_count_ok"])
                self.assertTrue(counts["output_marker_count_ok"])
                self.assertEqual(
                    report["extra_provider_request_turns"],
                    [
                        {
                            "turn": 62,
                            "extra_count": 1,
                            "requests": [
                                {
                                    "last_turn": 62,
                                    "request_marker": "CTXMARK_0062",
                                    "request_bytes": 3418554,
                                    "response_bytes": 51056,
                                    "response_marker": "ENDREPLY0062",
                                }
                            ],
                        }
                    ],
                )
                compaction = report["compaction"]
                self.assertTrue(compaction["observed"])
                self.assertTrue(compaction["detected_events"])
                self.assertEqual(compaction["events"], 2)
                self.assertEqual(
                    compaction["event_counts"],
                    {"session.compaction_complete": 1, "session.compaction_start": 1},
                )
                self.assertEqual(compaction["max_prompt_tokens_env"], 1_000_000)
                self.assertEqual(
                    compaction["request_bytes_drop_events"],
                    [
                        {
                            "turn": 63,
                            "from_turn": 62,
                            "from_bytes": 3423702,
                            "to_bytes": 166557,
                            "drop_bytes": 3257145,
                        }
                    ],
                )
                self.assertEqual(report["close"]["method"], "/exit")
                self.assertTrue(report["close"]["clean"])
                self.assertEqual(report["close"]["exit_status"], 0)
                self.assertIsNone(report["close"]["signal"])
                self.assertEqual(report["max_prompt_tokens_env"], 1_000_000)
                self.assertTrue(report["missing_markers"] == [])
            text = path.read_text()
            for pattern in (r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME="):
                self.assertIsNone(re.search(pattern, text))
            self.assertIn(arm, summary["arms"])
        if (results / "engine24_summary.json").exists():
            summary_text = (results / "engine24_summary.json").read_text()
            self.assertIn("optimize_minus_default", summary_text)
            for pattern in (r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME="):
                self.assertIsNone(re.search(pattern, summary_text))


if __name__ == "__main__":
    unittest.main(verbosity=2)
