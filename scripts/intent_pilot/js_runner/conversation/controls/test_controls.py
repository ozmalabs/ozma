#!/usr/bin/env python3
"""Automated checks for the J11 Node/Bun/Ozma provider controls comparison."""

from __future__ import annotations

import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import controls  # noqa: E402


class UtilityTests(unittest.TestCase):
    def test_rotating_orders_cover_each_engine(self):
        orders = controls.ROTATING_ORDERS
        self.assertEqual(len(orders), 3)
        for order in orders:
            self.assertEqual(sorted(order), ["bun", "node22", "ozma"])
            self.assertEqual(len(order), 3)
        counts = {}
        for order in orders:
            for engine in order:
                counts[engine] = counts.get(engine, 0) + 1
        self.assertEqual(counts, {"node22": 3, "bun": 3, "ozma": 3})

    def test_parse_smaps_rollup(self):
        parsed = controls._parse_smaps_rollup(
            "00400000-00401000 r-xp 00000000 00:00 0\n"
            "Rss:              1234 kB\n"
            "Pss:               567 kB\n"
            "Pss_Anon:          400 kB\n"
        )
        self.assertEqual(parsed, (567, 1234))
        self.assertIsNone(controls._parse_smaps_rollup("Pss: nope\n"))

    def test_classify_module_resolution_failure_is_sanitized(self):
        failure = controls.classify_failure(
            exit_status=1,
            timed_out=False,
            request_count=0,
            correct=False,
            stderr_text=(
                'error: Could not resolve: "node:sea"\n'
                "    at /tmp/secret-placeholder/index.js:9:42\n"
            ),
        )
        self.assertEqual(failure["class"], "module_resolution_error")
        self.assertEqual(failure["missing_builtin"], "node:sea")
        encoded = json.dumps(failure, sort_keys=True)
        self.assertNotIn("/tmp/", encoded)
        self.assertNotIn("secret-placeholder", encoded)
        self.assertNotIn("Could not resolve", encoded)

    def test_classify_timeout_and_no_request(self):
        timeout = controls.classify_failure(
            exit_status=None,
            timed_out=True,
            request_count=0,
            correct=False,
            stderr_text="",
        )
        self.assertEqual(timeout["class"], "timeout")
        no_request = controls.classify_failure(
            exit_status=2,
            timed_out=False,
            request_count=0,
            correct=False,
            stderr_text="some failure",
        )
        self.assertEqual(no_request["class"], "nonzero_exit_before_provider")
        self.assertIsNone(
            controls.classify_failure(
                exit_status=0,
                timed_out=False,
                request_count=1,
                correct=True,
                stderr_text="",
            )
        )

    def test_permission_grant_detection(self):
        flags = [
            "-p",
            "fixed",
            "--disable-builtin-mcps",
            "--no-auto-update",
            "--model",
            "claude-sonnet-4.6",
        ]
        self.assertEqual(controls.permission_grant_flags(flags), [])
        self.assertEqual(
            controls.permission_grant_flags(flags + ["--allow-all-tools"]),
            ["--allow-all-tools"],
        )
        self.assertEqual(
            controls.permission_grant_flags(flags + ["--allow-tool=foo"]),
            ["--allow-tool"],
        )

    def test_sanitization_patterns_catch_paths_and_prompt(self):
        self.assertTrue(controls.sanitization_violations('{"x":"/tmp/a"}'))
        self.assertTrue(controls.sanitization_violations('{"x":"/home/a"}'))
        self.assertTrue(
            controls.sanitization_violations('{"x":"Reply OK"}')
        )
        self.assertTrue(
            controls.sanitization_violations('{"x":"Bearer abc"}')
        )
        self.assertEqual(
            controls.sanitization_violations('{"x":"index.js"}'), []
        )


class StoredReportTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report_path = HERE / "results" / "j11_controls.json"
        cls.report = json.loads(cls.report_path.read_text())

    def test_stored_report_validates(self):
        self.assertEqual(controls.validate_report(self.report), [])
        self.assertEqual(
            self.report["experiment"], controls.EXPERIMENT
        )
        self.assertEqual(
            self.report["scope"].split(";")[0],
            "Separate controls base comparison only",
        )

    def test_nine_trials_across_three_rotating_orders(self):
        report = self.report
        trials = report["trials"]
        self.assertEqual(len(trials), 9)
        self.assertEqual(report["assembly"]["orders"], controls.ROTATING_ORDERS)
        self.assertEqual(report["assembly"]["total_trials"], 9)
        self.assertEqual(report["assembly"]["trials_per_engine"], 3)
        for index, trial in enumerate(trials, start=1):
            order_index = (index - 1) // 3
            position = (index - 1) % 3
            self.assertEqual(trial["sequence"], index)
            self.assertEqual(trial["order_index"], order_index)
            self.assertEqual(trial["position"], position)
            self.assertEqual(
                trial["engine"],
                controls.ROTATING_ORDERS[order_index][position],
            )
            self.assertEqual(
                trial["prompt_sha256"], controls.sha256_text(controls.PROMPT)
            )
            self.assertEqual(
                trial["reply_sha256"], controls.sha256_text(controls.REPLY)
            )
            self.assertEqual(trial["permission_grants"], [])
            self.assertEqual(
                trial["flags"]["permission_grant_flags"], []
            )
            self.assertTrue(trial["disposable_cleaned"])
            self.assertFalse(trial["workspace"]["trusted_folder_persisted"])
            self.assertTrue(trial["workspace"]["workdir_unchanged"])
            self.assertGreater(trial["wall_ms"], 0)
            self.assertIn("memory", trial)
            self.assertIn("peak_pss_kb", trial["memory"])
            self.assertIn("peak_rss_kb", trial["memory"])
        engine_counts = {}
        for trial in trials:
            engine_counts[trial["engine"]] = (
                engine_counts.get(trial["engine"], 0) + 1
            )
        self.assertEqual(
            engine_counts, {"node22": 3, "bun": 3, "ozma": 3}
        )

    def test_supported_node_and_ozma_controls(self):
        report = self.report
        for engine, expected_exe, expected_libnode in (
            ("node22", "node", False),
            ("ozma", "ozma-js", True),
        ):
            summary = report["engines"][engine]
            self.assertEqual(summary["status"], "supported")
            self.assertTrue(summary["supported"])
            self.assertEqual(summary["correct_trials"], 3)
            self.assertEqual(summary["exit_statuses"], [0, 0, 0])
            self.assertEqual(summary["request_counts"], [1, 1, 1])
            self.assertIsNone(summary["failure"])
            self.assertTrue(summary["binary_unchanged"])
            trials = [
                t for t in report["trials"] if t["engine"] == engine
            ]
            self.assertEqual(len(trials), 3)
            for trial in trials:
                self.assertTrue(trial["correct"])
                self.assertEqual(trial["exit_status"], 0)
                self.assertFalse(trial["timed_out"])
                self.assertTrue(trial["reply_correct"])
                self.assertEqual(trial["request_count"], 1)
                self.assertTrue(trial["single_request"])
                self.assertFalse(trial["login_prompt_seen"])
                self.assertIsNone(trial["failure"])
                self.assertEqual(
                    trial["credentials"]["request_auth_headers"], []
                )
                self.assertFalse(
                    trial["credentials"]["github_token_env_present"]
                )
                self.assertFalse(
                    trial["credentials"]["provider_api_key_env_present"]
                )
                self.assertFalse(
                    trial["credentials"][
                        "provider_bearer_token_env_present"
                    ]
                )
                request = trial["requests"][0]
                self.assertEqual(request["method"], "POST")
                self.assertEqual(request["path"], "/v1/messages")
                self.assertEqual(request["model"], controls.MODEL)
                self.assertTrue(request["stream"])
                self.assertGreaterEqual(request["messages"], 1)
                self.assertEqual(request["auth_headers"], [])
                memory = trial["memory"]
                self.assertGreater(memory["sample_count"], 0)
                self.assertGreater(memory["peak_pss_kb"], 0)
                self.assertGreater(memory["peak_rss_kb"], 0)
                self.assertGreater(memory["poll_interval_ms"], 0)
                proof = trial["proc_proof"]
                self.assertIsNotNone(proof)
                self.assertTrue(proof["captured"])
                self.assertTrue(proof["sample_while_model_waiting"])
                self.assertEqual(proof["process_count"], 1)
                self.assertEqual(proof["exe_basenames"], [expected_exe])
                self.assertTrue(proof["all_exe_paths_match_engine"])
                self.assertEqual(
                    proof["entry_script_basenames"], ["index.js"]
                )
                self.assertEqual(proof["libnode_mapped"], expected_libnode)
                self.assertEqual(proof["native_copilot_mappings"], 0)
                self.assertFalse(
                    proof["external_copilot_binary_seen"]
                )

    def test_bun_unsupported_is_reported_honestly(self):
        report = self.report
        summary = report["engines"]["bun"]
        self.assertEqual(summary["status"], "unsupported")
        self.assertFalse(summary["supported"])
        self.assertEqual(summary["correct_trials"], 0)
        self.assertEqual(summary["exit_statuses"], [1, 1, 1])
        self.assertEqual(summary["request_counts"], [0, 0, 0])
        self.assertEqual(
            summary["failure_classes"], ["module_resolution_error"]
        )
        self.assertIn("failure", summary)
        self.assertEqual(
            summary["failure"]["class"], "module_resolution_error"
        )
        self.assertEqual(
            summary["failure"]["missing_builtin"], "node:sea"
        )
        trials = [
            t for t in report["trials"] if t["engine"] == "bun"
        ]
        self.assertEqual(len(trials), 3)
        for trial in trials:
            self.assertFalse(trial["correct"])
            self.assertFalse(trial["reply_correct"])
            self.assertEqual(trial["exit_status"], 1)
            self.assertEqual(trial["request_count"], 0)
            self.assertEqual(trial["requests"], [])
            self.assertFalse(trial["single_request"])
            self.assertFalse(trial["timed_out"])
            self.assertIsNotNone(trial["failure"])
            self.assertEqual(
                trial["failure"]["class"], "module_resolution_error"
            )
            self.assertEqual(
                trial["failure"]["missing_builtin"], "node:sea"
            )
            self.assertIsNone(trial["proc_proof"])
            self.assertGreater(trial["wall_ms"], 0)
            self.assertIn("peak_pss_kb", trial["memory"])
            self.assertEqual(
                trial["credentials"]["request_auth_headers"], []
            )

    def test_network_credentials_and_requirements(self):
        report = self.report
        network = report["network"]
        self.assertEqual(network["interfaces"], ["lo"])
        self.assertFalse(network["default_route_present"])
        self.assertEqual(network["loopback_connect"], "allowed")
        self.assertEqual(network["external_connect"], "denied")
        self.assertFalse(network["credentials_in_child_env"])
        self.assertTrue(report["package"]["unchanged"])
        for key in (
            "nine_trials_completed",
            "three_rotating_orders",
            "same_prompt_and_reply",
            "no_tokens_or_credentials",
            "no_permission_grants",
            "loopback_only_namespace",
            "package_unchanged",
            "engine_binaries_unchanged",
            "unsupported_engines_reported_honestly",
            "sanitized_metadata_only",
        ):
            self.assertTrue(report["requirements"][key], key)

    def test_stored_report_is_sanitized_metadata_only(self):
        text = self.report_path.read_text()
        self.assertEqual(controls.sanitization_violations(text), [])
        self.assertNotIn(controls.PROMPT, text)
        self.assertNotIn("Reply OK", text)
        self.assertNotIn("stderr_text", text)
        self.assertNotIn("stdout_text", text)
        for key in controls._walk_keys(self.report):
            self.assertNotIn(key, controls.RAW_OUTPUT_KEYS)
        for pattern in (r"/tmp/", r"/home/", r"/applications/", r"/root/", r"Bearer\s"):
            self.assertIsNone(re.search(pattern, text))


class NetworkIsolationTests(unittest.TestCase):
    def test_net_check_only_enforces_loopback_only(self):
        proc = subprocess.run(
            [sys.executable, str(HERE / "controls.py"), "--net-check-only"],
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


class FullControlsTests(unittest.TestCase):
    def test_full_controls_end_to_end(self):
        base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
        with tempfile.TemporaryDirectory(prefix="ozma-j11-t-", dir=base) as tmp:
            output = Path(tmp) / "report.json"
            proc = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "controls.py"),
                    "--output",
                    str(output),
                ],
                capture_output=True,
                text=True,
                timeout=240,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
            report = json.loads(output.read_text())
            self.assertEqual(controls.validate_report(report), [])
            self.assertEqual(len(report["trials"]), 9)
            self.assertEqual(
                report["engines"]["node22"]["status"], "supported"
            )
            self.assertEqual(
                report["engines"]["ozma"]["status"], "supported"
            )
            bun = report["engines"]["bun"]
            self.assertIn(bun["status"], ("supported", "unsupported"))
            if bun["status"] == "unsupported":
                self.assertEqual(bun["correct_trials"], 0)
                self.assertEqual(bun["request_counts"], [0, 0, 0])
                self.assertEqual(
                    bun["failure"]["class"], "module_resolution_error"
                )
            else:
                self.assertEqual(bun["correct_trials"], 3)
            text = output.read_text()
            self.assertEqual(controls.sanitization_violations(text), [])
            self.assertNotIn(controls.PROMPT, text)
            for trial in report["trials"]:
                self.assertGreater(trial["wall_ms"], 0)
                self.assertIn("memory", trial)
                if trial["correct"]:
                    self.assertGreater(trial["memory"]["sample_count"], 0)
                    self.assertGreater(trial["memory"]["peak_pss_kb"], 0)
                    self.assertGreater(trial["memory"]["peak_rss_kb"], 0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
