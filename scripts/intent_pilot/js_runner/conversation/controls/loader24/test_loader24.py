#!/usr/bin/env python3
"""Automated checks for the loader24 original npm-loader.js controls."""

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
import loader24  # noqa: E402

PRIOR_J11_REPORT = HERE.parent / "results" / "j11_controls.json"
PRIOR_J11_REPORT_SHA256 = (
    "50cbea8a2cb2fe293c25491c67a58f14d6533caefea1151618a5fa58082f7868"
)


class UtilityTests(unittest.TestCase):
    def test_four_balanced_williams_blocks(self):
        orders = loader24.LATIN_ORDERS
        self.assertEqual(len(orders), 4)
        for order in orders:
            self.assertEqual(sorted(order), sorted(loader24.ARM_ORDER))
            self.assertEqual(len(order), 4)
        for arm in loader24.ARM_ORDER:
            positions = [
                order.index(arm) for order in orders
            ]
            self.assertEqual(sorted(positions), [0, 1, 2, 3])
            self.assertEqual(
                sum(order.count(arm) for order in orders), 4
            )
        adjacent_pairs = set()
        for order in orders:
            for left, right in zip(order, order[1:]):
                adjacent_pairs.add((left, right))
        self.assertEqual(len(adjacent_pairs), 12)

    def test_parse_smaps_rollup(self):
        parsed = loader24._parse_smaps_rollup(
            "00400000-00401000 r-xp 00000000 00:00 0\n"
            "Rss:              2345 kB\n"
            "Pss:               987 kB\n"
        )
        self.assertEqual(parsed, (987, 2345))
        self.assertIsNone(loader24._parse_smaps_rollup("Pss: nope\n"))

    def test_split_selector_markers_and_stats_validation(self):
        stderr = (
            b'OZMA_JS_SELECTION {"selected":true,"reason":"selected"}\n'
            b"ordinary line\n"
            b'OZMA_JS_STATS {"native_calls":71,"fallback_calls":0,'
            b'"peak_scratch_bytes":180}\n'
        )
        selections, stats, observer, residual, issues = (
            loader24.split_selector_markers(stderr)
        )
        self.assertEqual(issues, [])
        self.assertEqual(
            selections, [{"selected": True, "reason": "selected"}]
        )
        self.assertEqual(len(stats), 1)
        self.assertEqual(observer, 0)
        self.assertEqual(residual, b"ordinary line\n")
        self.assertEqual(loader24.validate_stats_object(stats[0]), [])

        bad = loader24.validate_stats_object(
            {
                "native_calls": 1,
                "fallback_calls": 0,
                "peak_scratch_bytes": 180,
                "direct_entry_calls": 1,
            }
        )
        self.assertTrue(bad)
        self.assertTrue(
            loader24.validate_stats_object(
                {
                    "native_calls": -1,
                    "fallback_calls": 0,
                    "peak_scratch_bytes": 180,
                }
            )
        )
        self.assertTrue(
            loader24.validate_stats_object(
                {
                    "native_calls": 1,
                    "fallback_calls": 0,
                    "peak_scratch_bytes": 99999,
                }
            )
        )

        _, _, observer_count, _, malformed_issues = (
            loader24.split_selector_markers(
                b"OZMA_JS_OBSERVER_STATS {}\n"
                b"OZMA_JS_SELECTION not-json\n"
            )
        )
        self.assertEqual(observer_count, 1)
        self.assertTrue(malformed_issues)

    def test_child_env_report_rejects_node_options_and_attribution(self):
        env = {
            "HOME": "x",
            "TMPDIR": "x",
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "TERM": "xterm-256color",
            "COPILOT_AUTO_UPDATE": "false",
            "COPILOT_OFFLINE": "true",
            "HTTP_PROXY": "http://127.0.0.1:1",
            "HTTPS_PROXY": "http://127.0.0.1:1",
            "ALL_PROXY": "http://127.0.0.1:1",
            "NO_PROXY": "127.0.0.1,localhost",
            "COPILOT_PROVIDER_BASE_URL": "http://127.0.0.1:1234",
            "COPILOT_PROVIDER_TYPE": "anthropic",
            "COPILOT_MODEL": "claude-sonnet-4.6",
        }
        clean = loader24.child_env_report(env)
        self.assertTrue(clean["clean"])
        self.assertFalse(clean["node_options_present"])
        self.assertFalse(clean["attribution_env_present"])
        dirty = dict(env)
        dirty["NODE_OPTIONS"] = "--require=observer.cjs"
        dirty["OZMA_JS_ATTRIBUTION"] = "1"
        report = loader24.child_env_report(dirty)
        self.assertFalse(report["clean"])
        self.assertTrue(report["node_options_present"])
        self.assertTrue(report["attribution_env_present"])
        self.assertIn("NODE_OPTIONS", report["forbidden_keys_present"])
        self.assertIn("OZMA_JS_ATTRIBUTION", report["forbidden_keys_present"])

    def test_permission_flag_detection(self):
        flags = ["-p", "fixed", "--disable-builtin-mcps", "--model", "x"]
        self.assertEqual(loader24.permission_flags_in(flags), [])
        self.assertEqual(
            loader24.permission_flags_in(flags + ["--allow-all-tools"]),
            ["--allow-all-tools"],
        )
        self.assertTrue(loader24.is_permission_flag("--allow-tool=foo"))

    def test_sanitization_patterns(self):
        self.assertTrue(
            loader24.sanitization_violations('{"x":"/tmp/a"}')
        )
        self.assertTrue(
            loader24.sanitization_violations('{"x":"/applications/a"}')
        )
        self.assertTrue(
            loader24.sanitization_violations(
                json.dumps({"x": loader24.PROMPT})
            )
        )
        self.assertTrue(
            loader24.sanitization_violations(
                json.dumps({"x": loader24.REPLY})
            )
        )
        self.assertTrue(
            loader24.sanitization_violations('{"x":"NODE_OPTIONS=1"}')
        )
        self.assertEqual(
            loader24.sanitization_violations('{"x":"npm-loader.js"}'), []
        )


class StoredReportTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report_path = HERE / "results" / "loader24.json"
        cls.report = json.loads(cls.report_path.read_text())
        cls.trials = cls.report["trials"]

    def test_prior_j11_report_was_not_changed(self):
        self.assertTrue(PRIOR_J11_REPORT.is_file())
        self.assertEqual(
            loader24.probe.sha256_file(PRIOR_J11_REPORT),
            PRIOR_J11_REPORT_SHA256,
        )

    def test_stored_report_validates(self):
        self.assertEqual(loader24.validate_report(self.report), [])
        self.assertEqual(
            self.report["experiment"], loader24.EXPERIMENT
        )
        self.assertTrue(self.report["entry"]["used_no_node_options"])
        self.assertTrue(
            self.report["entry"]["used_no_attribution_stacks"]
        )
        self.assertEqual(self.report["entry"]["basename"], "npm-loader.js")
        self.assertTrue(
            self.report["artifacts"]["host"]["version"].startswith("v24.")
        )

    def test_four_balanced_blocks_sixteen_trials(self):
        report = self.report
        trials = self.trials
        self.assertEqual(report["assembly"]["blocks"], 4)
        self.assertEqual(report["assembly"]["total_trials"], 16)
        self.assertEqual(report["assembly"]["trials_per_arm"], 4)
        self.assertEqual(report["assembly"]["arms"], loader24.ARM_ORDER)
        self.assertEqual(
            report["assembly"]["orders"],
            [list(order) for order in loader24.LATIN_ORDERS],
        )
        self.assertEqual(len(trials), 16)
        for index, trial in enumerate(trials, start=1):
            block_index = (index - 1) // 4
            position = (index - 1) % 4
            self.assertEqual(trial["sequence"], index)
            self.assertEqual(trial["block_index"], block_index)
            self.assertEqual(trial["position"], position)
            expected_arm = loader24.LATIN_ORDERS[block_index][position]
            self.assertEqual(trial["arm"], expected_arm)
            self.assertEqual(
                trial["selector_flags"],
                loader24.ARM_SPECS[expected_arm]["flags"],
            )
            self.assertTrue(trial["correct"])
            self.assertEqual(trial["issues"], [])
            self.assertIsNone(trial["failure"])
            self.assertEqual(trial["exit_status"], 0)
            self.assertEqual(trial["request_count"], 1)
            self.assertTrue(trial["single_request"])
            self.assertEqual(trial["reply_marker_count"], 1)
            self.assertTrue(trial["stdout_exact"])
            self.assertEqual(
                trial["stdout_sha256"],
                loader24.sha256_bytes(loader24.EXPECTED_STDOUT),
            )
            self.assertFalse(trial["login_prompt_seen"])
            self.assertEqual(trial["permission_flags_passed"], [])
            self.assertEqual(trial["permission_flags_in_cmdline"], [])
            self.assertEqual(trial["credentials"]["request_auth_headers"], [])
            self.assertTrue(trial["child_env"]["clean"])
            self.assertFalse(trial["child_env"]["node_options_present"])
            self.assertFalse(trial["child_env"]["attribution_env_present"])
            self.assertEqual(trial["observer_stats_records"], 0)
            self.assertTrue(trial["workspace"]["home_initially_empty"])
            self.assertTrue(trial["workspace"]["work_initially_empty"])
            self.assertTrue(trial["workspace"]["workdir_unchanged"])
            self.assertFalse(
                trial["workspace"]["trusted_folder_persisted"]
            )
            self.assertTrue(trial["disposable_cleaned"])
            memory = trial["memory"]
            self.assertGreater(memory["sample_count"], 0)
            self.assertGreater(memory["peak_pss_kb"], 0)
            self.assertGreater(memory["peak_rss_kb"], 0)
            self.assertGreater(trial["wall_ms"], 0)

    def test_arm_contracts_stats_memory_and_process_proof(self):
        report = self.report
        for arm_name in loader24.ARM_ORDER:
            spec = loader24.ARM_SPECS[arm_name]
            summary = report["arms"][arm_name]
            self.assertEqual(summary["status"], "ok")
            self.assertEqual(summary["trials"], 4)
            self.assertEqual(summary["correct_trials"], 4)
            self.assertEqual(summary["exit_statuses"], [0, 0, 0, 0])
            self.assertEqual(summary["request_counts"], [1, 1, 1, 1])
            self.assertEqual(summary["reply_marker_counts"], [1, 1, 1, 1])
            self.assertTrue(summary["identical_response"])
            self.assertEqual(
                summary["unique_stdout_sha256"],
                [loader24.sha256_bytes(loader24.EXPECTED_STDOUT)],
            )
            self.assertEqual(summary["issues"], [])
            self.assertGreater(summary["median_wall_ms"], 0)
            self.assertGreater(summary["median_peak_pss_kb"], 0)
            self.assertGreater(summary["median_peak_rss_kb"], 0)
            expected_stats = [1, 1, 1, 1] if spec["expect_stats"] else [0, 0, 0, 0]
            self.assertEqual(summary["stats_records"], expected_stats)
            if spec["expect_stats"]:
                self.assertEqual(summary["native_calls"], [71, 71, 71, 71])
            else:
                self.assertEqual(summary["native_calls"], [])
            self.assertEqual(
                summary["addon_mapped"], [spec["expect_addon"]] * 4
            )
            self.assertEqual(
                summary["optimize_for_size_arg_present"],
                [spec["expect_low_memory"]] * 4,
            )
            trials = [
                t for t in self.trials if t["arm"] == arm_name
            ]
            for trial in trials:
                selection = trial["selection"]
                self.assertIsNotNone(selection)
                self.assertEqual(trial["selection_records"], 1)
                self.assertIs(
                    selection["selected"], spec["expect_selected"]
                )
                self.assertEqual(selection["reason"], spec["expect_reason"])
                if spec["expect_stats"]:
                    self.assertEqual(len(trial["stats"]), 1)
                    self.assertEqual(
                        set(trial["stats"][0]), loader24.STATS_KEYS
                    )
                    self.assertGreater(
                        trial["stats_totals"]["native_calls"], 0
                    )
                else:
                    self.assertEqual(trial["stats"], [])
                proof = trial["proc_proof"]
                self.assertIsNotNone(proof)
                self.assertTrue(proof["captured"])
                self.assertEqual(proof["process_count"], 1)
                self.assertEqual(proof["exe_basenames"], ["ozma-js"])
                self.assertTrue(proof["all_exe_paths_match_host"])
                self.assertEqual(
                    proof["entry_script_basenames"], ["npm-loader.js"]
                )
                self.assertEqual(
                    proof["libnode_basenames"], ["libnode.so.137"]
                )
                self.assertIs(proof["addon_mapped"], spec["expect_addon"])
                self.assertTrue(proof["addon_mapping_matches_arm"])
                self.assertIs(
                    proof["preload_required_arg_present"],
                    spec["expect_selected"],
                )
                self.assertTrue(proof["preload_argument_matches_arm"])
                self.assertIs(
                    proof["optimize_for_size_arg_present"],
                    spec["expect_low_memory"],
                )
                self.assertTrue(proof["optimize_for_size_matches_arm"])
                self.assertEqual(
                    proof["permission_grant_flags_in_cmdline"], []
                )
                self.assertEqual(proof["native_copilot_mappings"], 0)
                self.assertFalse(proof["external_copilot_binary_seen"])
                self.assertEqual(
                    proof["proc_env_forbidden_keys_present"], []
                )
                self.assertEqual(
                    proof["proc_env_credential_keys_present"], []
                )
                self.assertTrue(proof["proc_env_node_options_absent"])
                self.assertTrue(proof["proc_env_attribution_absent"])
                self.assertEqual(
                    proof["proc_env_forbidden_keys_present"], []
                )

    def test_stats_has_no_attribution_stacks_or_node_options(self):
        report = self.report
        assembly = report["assembly"]
        self.assertTrue(assembly["stats_flag"])
        self.assertEqual(assembly["selector_stats_flag"], "--stats")
        self.assertFalse(assembly["attribution_stacks_enabled"])
        self.assertFalse(assembly["node_options_used"])
        self.assertFalse(assembly["observer_or_attribution_markers_expected"])
        self.assertEqual(assembly["permission_grants"], [])
        self.assertEqual(assembly["app_flags"]["permission_grants"], [])
        for trial in self.trials:
            self.assertEqual(trial["observer_stats_records"], 0)
            self.assertEqual(trial["child_env"]["ozma_js_env_keys_present"], [])
            self.assertEqual(
                trial["child_env"]["forbidden_keys_present"], []
            )
            self.assertFalse(trial["child_env"]["node_options_present"])
            self.assertFalse(trial["child_env"]["attribution_env_present"])
            for stats_obj in trial["stats"]:
                self.assertEqual(set(stats_obj), loader24.STATS_KEYS)
                self.assertFalse(
                    any(
                        key in stats_obj
                        for key in loader24.ATTRIBUTION_STATS_KEYS
                    )
                )
            self.assertEqual(trial["marker_issues"], [])
            self.assertEqual(
                trial["log_markers"]["github_login_logged"], False
            )
        requirements = report["requirements"]
        for key in (
            "four_balanced_blocks",
            "sixteen_trials",
            "four_trials_per_arm",
            "stats_flag_matches_check_loader",
            "no_attribution_stacks",
            "no_node_options",
            "exactly_one_synthetic_response",
            "identical_response_all_trials",
            "no_login_prompt",
            "no_tool_or_folder_grants",
            "loopback_only_namespace",
            "credentials_absent",
            "package_unchanged",
            "artifacts_unchanged",
            "workspace_and_disposable_clean",
            "shared_host_disclosed",
            "sanitized_metadata_only",
        ):
            self.assertTrue(requirements[key], key)

    def test_network_package_artifacts_and_shared_host_disclosure(self):
        report = self.report
        network = report["network"]
        self.assertEqual(network["interfaces"], ["lo"])
        self.assertFalse(network["default_route_present"])
        self.assertEqual(network["loopback_connect"], "allowed")
        self.assertEqual(network["external_connect"], "denied")
        self.assertFalse(network["credentials_in_child_env"])
        self.assertTrue(report["package"]["unchanged"])
        self.assertFalse(
            report["package"]["optional_native_package_present"]
        )
        for name in ("host", "selector", "preload", "addon"):
            artifact = report["artifacts"][name]
            self.assertTrue(artifact["unchanged"])
            self.assertEqual(artifact["sha256"], artifact["sha256_after"])
        shared = report["shared_host"]
        self.assertTrue(shared["shared_host"])
        self.assertFalse(shared["exclusive_cpu_memory_isolation"])
        self.assertEqual(shared["cpu_memory_pinning"], "none")
        self.assertEqual(len(shared["load_average_start"]), 3)
        self.assertEqual(len(shared["load_average_end"]), 3)
        self.assertIn("shared host", shared["disclosure"].lower())
        self.assertTrue(report["limits"])

    def test_stored_report_is_sanitized_metadata_only(self):
        text = self.report_path.read_text()
        self.assertEqual(loader24.sanitization_violations(text), [])
        self.assertNotIn(loader24.PROMPT, text)
        self.assertNotIn(loader24.REPLY, text)
        self.assertNotIn("stdout_text", text)
        self.assertNotIn("stderr_text", text)
        for key in loader24._walk_keys(self.report):
            self.assertNotIn(key, loader24.RAW_OUTPUT_KEYS)
        for pattern in (
            r"/tmp/",
            r"/home/",
            r"/applications/",
            r"/root/",
            r"Bearer\s",
        ):
            self.assertIsNone(re.search(pattern, text))


class NetworkIsolationTests(unittest.TestCase):
    def test_net_check_only_enforces_loopback_only(self):
        proc = subprocess.run(
            [sys.executable, str(HERE / "loader24.py"), "--net-check-only"],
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


class FullLoader24Tests(unittest.TestCase):
    def test_full_loader24_end_to_end(self):
        base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
        with tempfile.TemporaryDirectory(prefix="ozma-loader24-t-", dir=base) as tmp:
            output = Path(tmp) / "report.json"
            proc = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "loader24.py"),
                    "--output",
                    str(output),
                ],
                capture_output=True,
                text=True,
                timeout=300,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
            report = json.loads(output.read_text())
            self.assertEqual(loader24.validate_report(report), [])
            self.assertEqual(len(report["trials"]), 16)
            self.assertEqual(
                [t["arm"] for t in report["trials"]],
                [
                    arm
                    for order in loader24.LATIN_ORDERS
                    for arm in order
                ],
            )
            for rule in (
                "four_balanced_blocks",
                "sixteen_trials",
                "four_trials_per_arm",
                "stats_flag_matches_check_loader",
                "no_attribution_stacks",
                "no_node_options",
                "exactly_one_synthetic_response",
                "identical_response_all_trials",
                "no_login_prompt",
                "no_tool_or_folder_grants",
                "shared_host_disclosed",
            ):
                self.assertTrue(report["requirements"][rule], rule)
            for arm_name in loader24.ARM_ORDER:
                summary = report["arms"][arm_name]
                self.assertEqual(summary["status"], "ok")
                self.assertEqual(summary["correct_trials"], 4)
                self.assertTrue(summary["identical_response"])
                self.assertGreater(summary["median_peak_pss_kb"], 0)
                self.assertGreater(summary["median_peak_rss_kb"], 0)
                self.assertGreater(summary["median_wall_ms"], 0)
            text = output.read_text()
            self.assertEqual(loader24.sanitization_violations(text), [])
            self.assertNotIn(loader24.PROMPT, text)
            self.assertNotIn(loader24.REPLY, text)
            self.assertEqual(
                loader24.probe.sha256_file(PRIOR_J11_REPORT),
                PRIOR_J11_REPORT_SHA256,
            )


if __name__ == "__main__":
    unittest.main(verbosity=2)
