#!/usr/bin/env python3
"""Tests for J12 sustained 650-turn Node24/npm-loader PTY trials."""

from __future__ import annotations

import json
import re
import socket
import subprocess
import sys
import tempfile
import unittest
from datetime import datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import sustained  # noqa: E402

FORBIDDEN_PATTERNS = (
    r"/tmp/",
    r"/home/",
    r"/applications/",
    r"Bearer\s",
    r"HOME=",
)


def assert_sanitized(case: unittest.TestCase, text: str) -> None:
    for pattern in FORBIDDEN_PATTERNS:
        case.assertIsNone(re.search(pattern, text), pattern)


class UnitTests(unittest.TestCase):
    def test_synthetic_reply_lines_and_marker(self):
        reply = sustained.pty_engine24.synthetic_reply(12, 1000)
        self.assertIn('const record_12_999 = {name:"sample", count:12987};', reply)
        self.assertTrue(reply.endswith("ENDREPLY0012"))
        self.assertEqual(reply.count("\n"), 1002)

    def test_request_bytes_change_detects_drops(self):
        change = sustained.request_bytes_change(
            [(0, 100), (1, 250), (2, 80), (3, 90)]
        )
        self.assertFalse(change["request_bytes_monotonic_non_decreasing"])
        self.assertEqual(change["max_request_bytes_drop"], 170)
        self.assertEqual(len(change["request_bytes_drop_events"]), 1)
        self.assertEqual(change["request_bytes_drop_events"][0]["turn"], 2)

    def test_classify_extra_requests_compaction_vs_unaccounted(self):
        extras = [
            {
                "turn": 62,
                "requests": [
                    {
                        "request_index": 63,
                        "timestamp_utc": "2026-01-01T00:00:00.000Z",
                        "request_marker": "CTXMARK_0062",
                        "last_turn": 62,
                        "request_bytes": 3418554,
                        "response_marker": "ENDREPLY0062",
                        "response_bytes": 51056,
                        "response_delivered": True,
                    }
                ],
            },
            {
                "turn": 20,
                "requests": [
                    {
                        "request_index": 21,
                        "timestamp_utc": "2026-01-01T00:00:00.000Z",
                        "request_marker": "CTXMARK_0020",
                        "last_turn": 20,
                        "request_bytes": 100,
                        "response_marker": "ENDREPLY0020",
                        "response_bytes": 10,
                        "response_delivered": True,
                    }
                ],
            },
        ]
        points = [(0, 50), (20, 100), (21, 120), (62, 3423702), (63, 166557)]
        classified, associated, unaccounted = sustained.classify_extra_requests(
            extras, points, True
        )
        self.assertEqual(associated, 1)
        self.assertEqual(unaccounted, 1)
        self.assertEqual(len(classified), 2)
        by_turn = {item["turn"]: item for item in classified}
        self.assertTrue(by_turn[62]["compaction_associated"])
        self.assertTrue(by_turn[62]["drop_after_turn"])
        self.assertFalse(by_turn[20]["compaction_associated"])

    def test_sanitize_text_removes_host_paths_and_secrets(self):
        raw = (
            "trace /tmp/opencode/secret /home/user/file /applications/data/x "
            "Authorization: Bearer abc.def-123 GH_TOKEN=ghp_xxx"
        )
        cleaned = sustained.sanitize_text(raw)
        assert_sanitized(self, cleaned)
        self.assertNotIn("abc.def-123", cleaned)
        self.assertNotIn("ghp_xxx", cleaned)

    def test_read_only_helper_hash_unchanged(self):
        self.assertEqual(
            sustained.sha256_file(sustained.PTY_ENGINE24_PATH),
            sustained.PTY_ENGINE24_EXPECTED_SHA256,
        )

    def test_fixture_transient_bad_request_recorded_and_recovers(self):
        import http.client

        with sustained.model_server(3) as server:
            port = server.server_port
            raw = socket.create_connection(("127.0.0.1", port), timeout=3)
            try:
                raw.sendall(
                    b"POST /v1/messages HTTP/1.1\r\n"
                    b"Host: 127.0.0.1\r\n"
                    b"Content-Length: not-a-number\r\n"
                    b"Connection: close\r\n\r\n"
                )
                response = b""
                while True:
                    chunk = raw.recv(4096)
                    if not chunk:
                        break
                    response += chunk
            finally:
                raw.close()
            self.assertIn(b"400", response.split(b"\r\n", 1)[0])
            self.assertEqual(len(server.fixture_issues), 1)
            issue = server.fixture_issues[0]
            self.assertEqual(issue["event"], "request_read_error")
            self.assertEqual(issue["error_type"], "ValueError")

            payload = json.dumps(
                {
                    "model": sustained.MODEL,
                    "stream": False,
                    "messages": [
                        {
                            "role": "user",
                            "content": "CTXMARK_0007 generate a sample",
                        }
                    ],
                }
            ).encode()
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            try:
                conn.request(
                    "POST",
                    "/v1/messages",
                    body=payload,
                    headers={"Content-Type": "application/json"},
                )
                resp = conn.getresponse()
                data = resp.read()
            finally:
                conn.close()
            self.assertEqual(resp.status, 200)
            self.assertIn(b"ENDREPLY0007", data)
            self.assertEqual(len(server.history), 1)
            record = server.history[0]
            self.assertEqual(record["kind"], "messages")
            self.assertEqual(record["request_marker"], "CTXMARK_0007")
            self.assertEqual(record["response_marker"], "ENDREPLY0007")
            self.assertTrue(record["response_delivered"])
            self.assertTrue(record["response_finished_utc"].endswith("Z"))
            self.assertEqual(len(server.fixture_issues), 1)


class NetworkTests(unittest.TestCase):
    def test_net_check_only(self):
        proc = subprocess.run(
            [sys.executable, str(HERE / "sustained.py"), "--net-check-only"],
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
        self.assertFalse(policy["credentials_in_child_env"])
        self.assertFalse(policy["ambient_env_forwarded"])


class SmallArmTests(unittest.TestCase):
    def run_arm(self, arm: str, tmp: str) -> dict:
        output = Path(tmp) / f"sustained_{arm}.json"
        proc = subprocess.run(
            [
                sys.executable,
                str(HERE / "sustained.py"),
                "--arm",
                arm,
                "--turns",
                "2",
                "--lines",
                "3",
                "--settle",
                "0",
                "--checkpoint-every",
                "1",
                "--arm-limit",
                "120",
                "--results-dir",
                tmp,
                "--output",
                str(output),
            ],
            capture_output=True,
            text=True,
            timeout=150,
        )
        self.assertEqual(proc.returncode, 0, proc.stdout[-2000:] + proc.stderr[-2000:])
        report = json.loads(output.read_text())
        self.assertTrue(report["completed"])
        self.assertFalse(report["timed_out"])
        self.assertIsNone(report["failure"])
        self.assertEqual(report["turns_requested"], 2)
        self.assertEqual(report["turns_completed"], 2)
        self.assertEqual(report["observed_output_markers"], 2)
        self.assertEqual(report["missing_markers"], [])
        counts = report["counts_distinct"]
        self.assertEqual(counts["turn_completion_request_count"], 2)
        self.assertEqual(counts["matched_completion_response_count"], 2)
        self.assertEqual(counts["provider_request_count"], 2)
        self.assertEqual(counts["server_response_count"], 2)
        self.assertEqual(counts["extra_provider_request_count"], 0)
        self.assertTrue(counts["request_count_ok"])
        self.assertTrue(counts["response_count_ok"])
        self.assertTrue(counts["output_marker_count_ok"])
        self.assertEqual(report["close"]["method"], "/exit")
        self.assertTrue(report["close"]["clean"])
        self.assertEqual(report["close"]["exit_status"], 0)
        self.assertIsNone(report["close"]["signal"])
        self.assertEqual(report["max_prompt_tokens_env"], 1_000_000)
        self.assertEqual(report["tool_grants"], [])
        self.assertEqual(
            report["credentials"],
            {
                "github_token_env": False,
                "provider_api_key_env": False,
                "provider_bearer_token_env": False,
            },
        )
        self.assertEqual(report["network"]["interfaces"], ["lo"])
        self.assertEqual(report["network"]["external_connect"], "denied")
        self.assertTrue(report["workspace"]["disposable_cleaned"])
        self.assertTrue(report["workspace"]["workdir_unchanged"])
        self.assertFalse(report["workspace"]["trusted_folder_persisted"])
        self.assertTrue(report["workspace"]["session_only_folder_confirmation"])
        self.assertEqual(report["fixture"]["issue_count"], 0)
        self.assertEqual(len(report["rows"]), 2)
        self.assertEqual(len(report["checkpoints"]), 2)
        self.assertEqual(report["row_fields"], sustained.ROW_FIELDS)
        for row in report["rows"]:
            self.assertEqual(len(row), len(sustained.ROW_FIELDS))
            self.assertTrue(row[1].endswith("Z"))
            self.assertGreater(row[17], 0)
            self.assertGreater(row[20], 0)
            self.assertGreaterEqual(row[21], 1)
        for checkpoint in report["checkpoints"]:
            self.assertIn("timestamp_utc", checkpoint)
            self.assertTrue(checkpoint["timestamp_utc"].endswith("Z"))
            self.assertGreater(checkpoint["pss_kib"], 0)
            self.assertGreater(checkpoint["rss_kib"], 0)
            self.assertTrue(checkpoint["process_breakdown"])
        self.assertTrue(report["completion_checks"]["ok"], report["completion_checks"])
        self.assertTrue(report["integrity_after"]["package_unchanged"])
        self.assertTrue(report["integrity_after"]["pty_engine24_unchanged"])
        assert_sanitized(self, output.read_text())
        return report

    def test_default_and_optimize_small_arms(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-sustained-test-",
            dir="/tmp/opencode" if Path("/tmp/opencode").is_dir() else None,
        ) as tmp:
            default = self.run_arm("default", tmp)
            optimize = self.run_arm("optimize_for_size", tmp)
            self.assertEqual(default["node_options"], [])
            self.assertEqual(optimize["node_options"], ["--optimize-for-size"])
            self.assertEqual(default["engine_runtime_version"], "v24.22.1")
            summary = json.loads((Path(tmp) / "sustained_summary.json").read_text())
            self.assertIn("optimize_for_size_minus_default", summary["arms"])
            assert_sanitized(self, json.dumps(summary, sort_keys=True))


class StoredSustainedResultsTests(unittest.TestCase):
    def check_report(self, arm: str, filename: str) -> dict:
        results = HERE / "results"
        path = results / filename
        if not path.exists():
            self.skipTest(f"{filename} not generated yet")
        raw = path.read_text()
        assert_sanitized(self, raw)
        report = json.loads(raw)
        self.assertEqual(report["arm"], arm)
        self.assertEqual(report["engine_runtime_version"], "v24.22.1")
        self.assertEqual(
            report["entry"],
            "original npm-loader.js (falls back to official index.js)",
        )
        self.assertEqual(report["copilot_version"], "1.0.63")
        self.assertEqual(report["max_prompt_tokens_env"], 1_000_000)
        self.assertEqual(report["arm_limit_seconds"], 75 * 60)
        self.assertTrue(report["completion_checks"]["ok"], report["completion_checks"])
        self.assertTrue(report["integrity_after"]["package_unchanged"])
        self.assertTrue(report["integrity_after"]["pty_engine24_unchanged"])
        self.assertEqual(report["tool_grants"], [])
        for key in ("github_token_env", "provider_api_key_env", "provider_bearer_token_env"):
            self.assertFalse(report["credentials"][key])
        self.assertEqual(report["network"]["interfaces"], ["lo"])
        self.assertEqual(report["network"]["external_connect"], "denied")
        self.assertTrue(report["workspace"]["disposable_cleaned"])
        self.assertTrue(report["workspace"]["workdir_unchanged"])
        self.assertFalse(report["workspace"]["trusted_folder_persisted"])
        self.assertTrue(report["started_at_utc"].endswith("Z"))
        self.assertTrue(report["finished_at_utc"].endswith("Z"))
        self.assertIn("fixture", report)
        self.assertEqual(report["fixture"]["issue_count"], len(report["fixture"]["issues"]))
        if report.get("completed"):
            self.assertEqual(report["turns_requested"], 650)
            self.assertEqual(report["turns_completed"], 650)
            self.assertEqual(report["observed_output_markers"], 650)
            self.assertEqual(report["missing_markers"], [])
            counts = report["counts_distinct"]
            self.assertEqual(counts["turn_completion_request_count"], 650)
            self.assertEqual(counts["matched_completion_response_count"], 650)
            self.assertEqual(counts["observed_output_marker_count"], 650)
            self.assertEqual(
                counts["provider_request_count"], 650 + counts["extra_provider_request_count"]
            )
            self.assertEqual(
                counts["server_response_count"], counts["provider_request_count"]
            )
            self.assertEqual(
                counts["compaction_extra_request_count"],
                counts["extra_provider_request_count"],
            )
            self.assertEqual(counts["unaccounted_extra_provider_request_count"], 0)
            self.assertEqual(counts["provider_requests_without_completed_output"], 0)
            self.assertTrue(counts["request_count_ok"])
            self.assertTrue(counts["response_count_ok"])
            self.assertTrue(counts["output_marker_count_ok"])
            compaction = report["compaction"]
            self.assertTrue(compaction["observed"])
            self.assertTrue(compaction["detected_events"])
            self.assertEqual(compaction["compaction_start_count"], 1)
            self.assertEqual(compaction["compaction_complete_count"], 1)
            self.assertEqual(compaction["compaction_start_complete_event_count"], 2)
            self.assertEqual(compaction["events"], 2)
            self.assertEqual(compaction["truncation_event_count"], 513)
            self.assertEqual(
                compaction["all_event_count"],
                compaction["event_counts"]["session.compaction_start"]
                + compaction["event_counts"]["session.compaction_complete"]
                + compaction["event_counts"]["session.truncation"],
            )
            self.assertEqual(
                len(compaction["compaction_associated_request_bytes_drops"]), 1
            )
            self.assertEqual(compaction["other_request_bytes_drop_count"], 5)
            self.assertEqual(len(compaction["request_bytes_drop_events"]), 6)
            self.assertTrue(
                compaction["compaction_associated_request_bytes_drops"][0][
                    "associated_with_extra_request_turn"
                ]
            )
            self.assertGreaterEqual(compaction["max_request_bytes_drop"], 1)
            self.assertEqual(len(report["rows"]), 650)
            self.assertEqual(len(report["checkpoints"]), 65)
            self.assertEqual(len(report["provider_request_timeline"]), 651)
            self.assertTrue(
                all(
                    item["response_delivered"]
                    for item in report["provider_request_timeline"]
                )
            )
            self.assertEqual(report["close"]["method"], "/exit")
            self.assertTrue(report["close"]["clean"])
            self.assertEqual(report["close"]["exit_status"], 0)
            self.assertIsNone(report["close"]["signal"])
        return report

    def test_stored_sustained_arms_and_summary(self):
        results = HERE / "results"
        default = self.check_report("default", "sustained_default.json")
        optimize = self.check_report(
            "optimize_for_size", "sustained_optimize_for_size.json"
        )
        summary_path = results / "sustained_summary.json"
        if not summary_path.exists():
            self.skipTest("sustained_summary.json not generated yet")
        summary_raw = summary_path.read_text()
        assert_sanitized(self, summary_raw)
        summary = json.loads(summary_raw)
        if default.get("completed") and optimize.get("completed"):
            self.assertTrue(summary["all_requested_arms_completed"])
            self.assertEqual(summary["status"], "finished")
            self.assertIn("optimize_for_size_minus_default", summary["arms"])
            self.assertTrue(summary["integrity_after"]["package_unchanged"])
            self.assertTrue(summary["integrity_after"]["pty_engine24_unchanged"])
            self.assertEqual(summary["pty_engine24_read_only"]["relative_path"],
                             "../../session/newer/pty_engine24.py")


if __name__ == "__main__":
    unittest.main(verbosity=2)
