#!/usr/bin/env python3
"""Tests for the J11 1.0.63 -p recovery injection probe and stored evidence."""

from __future__ import annotations

import copy
import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import recovery_probe  # noqa: E402


EXPECTED_CASE = {
    "401": {
        "requests": 3,
        "retries": 2,
        "exit_code": 1,
        "marker": "auth_error",
        "retry_notices": 2,
        "reported_retries": None,
    },
    "malformed_stream": {
        "requests": 6,
        "retries": 5,
        "exit_code": 1,
        "marker": "stream_parse_error",
        "retry_notices": 5,
        "reported_retries": 5,
    },
    "connection_drop": {
        "requests": 6,
        "retries": 5,
        "exit_code": 1,
        "marker": "connection_reset",
        "retry_notices": 5,
        "reported_retries": 5,
    },
    "held_ctrl_c": {
        "requests": 1,
        "retries": 0,
        "exit_code": 0,
        "marker": "cancelled_by_user",
        "retry_notices": 0,
        "reported_retries": None,
    },
}


def assert_sanitized(case: unittest.TestCase, text: str) -> None:
    forbidden = [
        r"/tmp/",
        r"/home/",
        r"/applications/",
        r"/root/",
        r"/proc/",
        r"ghp_[A-Za-z0-9]",
        r"github_pat_",
        r"sk-ant-",
        r"Bearer\s",
        r"(?<![A-Za-z])Authorization",
        r"\bHOME=",
        r"\bGITHUB_TOKEN=",
        r"\bCOPILOT_PROVIDER_API_KEY=",
        r"Reply OK",
        r"https?://",
    ]
    for pattern in forbidden:
        case.assertIsNone(
            re.search(pattern, text), f"sanitized report leaked {pattern}"
        )


class StoredEvidenceTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.path = HERE / "results" / "recovery.json"
        cls.text = cls.path.read_text(encoding="utf-8")
        cls.report = json.loads(cls.text)
        cls.cases = {
            (case["injection"], case["runtime"]): case
            for case in cls.report["cases"]
        }

    def test_report_validates(self):
        self.assertEqual(recovery_probe.validate_report(self.report), [])

    def test_stored_evidence_is_compact_and_sanitized(self):
        assert_sanitized(self, self.text)
        self.assertFalse(self.report["harness"]["prompt_text_stored"])
        self.assertTrue(self.report["harness"]["synthetic_prompt_used"])
        self.assertFalse(self.report["harness"]["credentials_or_grants"])

    def test_no_failures_or_timeouts_and_all_clean(self):
        self.assertEqual(self.report["failures"], [])
        self.assertEqual(self.report["summary"]["case_count"], 8)
        self.assertTrue(self.report["summary"]["all_cases_within_wall_bound"])
        self.assertTrue(self.report["summary"]["all_disposable_cleaned"])
        self.assertTrue(self.report["summary"]["all_workdirs_unchanged"])
        self.assertTrue(self.report["summary"]["all_requests_no_auth_headers"])
        self.assertTrue(self.report["summary"]["all_request_shapes_ok"])
        self.assertTrue(self.report["summary"]["all_runtimes_match"])
        self.assertTrue(self.report["package"]["unchanged"])

    def test_four_injections_match_across_both_runtimes(self):
        self.assertEqual(
            set(self.cases),
            {
                (injection, runtime)
                for injection in EXPECTED_CASE
                for runtime in recovery_probe.RUNTIMES
            },
        )
        self.assertTrue(self.report["comparison"]["all_equal"])
        for injection, expected in EXPECTED_CASE.items():
            for runtime in recovery_probe.RUNTIMES:
                case = self.cases[(injection, runtime)]
                label = f"{injection}/{runtime}"
                with self.subTest(case=label):
                    self.assertEqual(case["request_count"], expected["requests"])
                    self.assertEqual(case["retry_count"], expected["retries"])
                    self.assertEqual(case["tcp_connections"], expected["requests"])
                    self.assertEqual(case["exit_code"], expected["exit_code"])
                    self.assertIsNone(case["signal_number"])
                    self.assertFalse(case["timed_out"])
                    self.assertFalse(case["forced_kill"])
                    self.assertTrue(case["request_shape_ok"])
                    self.assertFalse(case["request_auth_headers_present"])
                    self.assertEqual(
                        case["cli_retry_notices"], expected["retry_notices"]
                    )
                    self.assertEqual(
                        case["cli_reported_retries"], expected["reported_retries"]
                    )
                    self.assertEqual(
                        case["request_times_ms"],
                        sorted(case["request_times_ms"]),
                    )
                    self.assertLessEqual(
                        case["wall_ms"],
                        recovery_probe.WALL_BOUND_S * 1000,
                    )
                    self.assertTrue(case["disposable_cleaned"])
                    self.assertTrue(case["workdir_unchanged"])
                    self.assertFalse(case["trusted_folder_persisted"])
                    self.assertEqual(case["server_errors"], 0)
                    markers = case["markers"]
                    self.assertTrue(markers[expected["marker"]])
                    self.assertFalse(markers["login_prompt"])
                    for name, value in markers.items():
                        if name not in (expected["marker"], "login_prompt"):
                            self.assertFalse(value, f"{label}: unexpected {name}")
                if injection == "held_ctrl_c":
                    self.assertTrue(case["held_request_seen_before_sigint"])
                    self.assertTrue(case["sigint_sent"])

    def test_validator_rejects_tampered_retry_count(self):
        tampered = copy.deepcopy(self.report)
        tampered["cases"][0]["retry_count"] += 1
        self.assertTrue(recovery_probe.validate_report(tampered))

    def test_validator_rejects_sanitizer_regression(self):
        tampered = copy.deepcopy(self.report)
        tampered["scope"] += " Reply OK"
        text = json.dumps(tampered, sort_keys=True)
        with self.assertRaises(AssertionError):
            assert_sanitized(self, text)


class NetworkPolicyTests(unittest.TestCase):
    def test_net_check_only_is_loopback_only(self):
        proc = subprocess.run(
            [
                sys.executable,
                str(HERE / "recovery_probe.py"),
                "--net-check-only",
            ],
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


class LiveSubsetTests(unittest.TestCase):
    def test_live_401_and_held_ctrl_c_pair(self):
        base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
        with tempfile.TemporaryDirectory(prefix="ozma-recovery-t-", dir=base) as tmp:
            output = Path(tmp) / "live.json"
            proc = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "recovery_probe.py"),
                    "--only",
                    "401",
                    "--only",
                    "held_ctrl_c",
                    "--output",
                    str(output),
                ],
                capture_output=True,
                text=True,
                timeout=90,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
            text = output.read_text(encoding="utf-8")
            assert_sanitized(self, text)
            report = json.loads(text)
            self.assertEqual(recovery_probe.validate_report(report), [])
            self.assertEqual(report["failures"], [])
            self.assertEqual(report["summary"]["case_count"], 4)
            self.assertTrue(report["comparison"]["all_equal"])
            cases = {
                (case["injection"], case["runtime"]): case
                for case in report["cases"]
            }
            self.assertEqual(
                set(cases),
                {
                    (injection, runtime)
                    for injection in ("401", "held_ctrl_c")
                    for runtime in recovery_probe.RUNTIMES
                },
            )
            for runtime in recovery_probe.RUNTIMES:
                self.assertEqual(
                    cases[("401", runtime)]["request_count"], 3
                )
                self.assertEqual(cases[("401", runtime)]["exit_code"], 1)
                self.assertTrue(
                    cases[("401", runtime)]["markers"]["auth_error"]
                )
                self.assertEqual(
                    cases[("held_ctrl_c", runtime)]["request_count"], 1
                )
                self.assertEqual(
                    cases[("held_ctrl_c", runtime)]["exit_code"], 0
                )
                self.assertTrue(
                    cases[("held_ctrl_c", runtime)]["markers"][
                        "cancelled_by_user"
                    ]
                )
                self.assertTrue(
                    cases[("held_ctrl_c", runtime)]["sigint_sent"]
                )


if __name__ == "__main__":
    unittest.main(verbosity=2)
