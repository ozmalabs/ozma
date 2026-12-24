#!/usr/bin/env python3
"""Tests for the J12 V8 policy runner, Rust selector and preserved evidence."""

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
RESULTS = HERE / "results"
CRITERIA = HERE / "criteria.json"
SELECTOR = HERE / "selector" / "target" / "release" / "j12-policy-select"
SANITIZE_PATTERNS = (r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME=")


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run_runner(args: list[str], timeout: int = 180) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(HERE / "policy_runner.py"), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
    )


def assert_sanitized(text: str) -> None:
    for pattern in SANITIZE_PATTERNS:
        if re.search(pattern, text):
            raise AssertionError(f"unsanitized pattern found: {pattern}")


class CriteriaAndPreflightTests(unittest.TestCase):
    def test_criteria_frozen_before_arms(self):
        freeze = json.loads((RESULTS / "criteria_freeze.json").read_text())
        source_sha = sha256_file(CRITERIA)
        self.assertEqual(freeze["criteria_sha256"], source_sha)
        self.assertEqual(sha256_file(RESULTS / "criteria.json"), source_sha)
        self.assertTrue(freeze["frozen_before_any_arm"])
        criteria = json.loads(CRITERIA.read_text())
        forbidden = criteria["constraints"]["forbidden_node_options_substrings"]
        all_options = [
            opt
            for candidate in criteria["screening"]["candidates"]
            for opt in candidate["node_options"]
        ]
        for opt in all_options:
            for bad in forbidden:
                self.assertNotIn(bad.lower(), opt.lower())
        self.assertNotIn("--expose-gc", all_options)
        self.assertNotIn("--optimize-for-size", criteria["screening"]["baseline"]["node_options"])

    def test_preflight_flags_and_child_inheritance(self):
        report = json.loads((RESULTS / "preflight.json").read_text())
        self.assertEqual(report["engine"]["runtime_version"], "v24.22.1")
        for flag in (
            "--heap-growing-percent",
            "--max-semi-space-size",
            "--optimize-for-size",
        ):
            self.assertTrue(report["flags_support"]["supported"][flag], flag)
        for name, record in report["runtime_acceptance"].items():
            self.assertEqual(record["exit_status"], 0, name)
            self.assertTrue(record["exec_argv_matches"], name)
        self.assertTrue(report["invalid_flag_rejected"]["rejected"])
        self.assertTrue(report["child_inheritance"]["child_inherited_options"])
        my_entries = report["child_inheritance"]["process_evidence"]["entries"]
        scripts = {entry["script_basename"] for entry in my_entries}
        self.assertIn("npm-loader.js", scripts)
        self.assertIn("index.js", scripts)
        for entry in my_entries:
            self.assertEqual(
                entry["node_options_present"],
                ["--heap-growing-percent=20", "--max-semi-space-size=8"],
            )
        self.assertTrue(report["package"]["unchanged"])
        self.assertTrue(report["no_forced_full_gc"])
        self.assertEqual(
            report["node_options_allowlist"]["--max-semi-space-size=8"]["allowed"], True
        )
        self.assertEqual(
            report["node_options_allowlist"]["--heap-growing-percent=20"]["allowed"],
            False,
        )
        assert_sanitized((RESULTS / "preflight.json").read_text())


class RunnerTests(unittest.TestCase):
    def test_network_isolation(self):
        proc = run_runner(["--mode", "net-check-only"], timeout=30)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        policy = json.loads(proc.stdout)
        self.assertEqual(policy["interfaces"], ["lo"])
        self.assertFalse(policy["default_route_present"])
        self.assertEqual(policy["loopback_connect"], "allowed")
        self.assertEqual(policy["external_connect"], "denied")

    def test_small_baseline_and_candidate_pair(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-policy-test-", dir="/tmp/opencode"
        ) as tmp:
            tmp_path = Path(tmp)
            freeze = run_runner(
                [
                    "--mode",
                    "freeze",
                    "--criteria",
                    str(CRITERIA),
                    "--results-dir",
                    tmp,
                ],
                timeout=30,
            )
            self.assertEqual(freeze.returncode, 0, freeze.stderr)
            proc = run_runner(
                [
                    "--mode",
                    "screen",
                    "--criteria",
                    str(CRITERIA),
                    "--results-dir",
                    tmp,
                    "--only-candidate",
                    "hgp20_mss8",
                    "--turns",
                    "1",
                    "--lines",
                    "3",
                    "--settle",
                    "0",
                    "--checkpoint-every",
                    "1",
                    "--arm-limit",
                    "120",
                ],
                timeout=120,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
            summary = json.loads((tmp_path / "screening_runs.json").read_text())
            self.assertTrue(summary["all_runs_valid"])
            self.assertEqual(len(summary["runs"]), 2)
            for role, expected_options in (
                ("baseline", []),
                ("candidate", ["--heap-growing-percent=20", "--max-semi-space-size=8"]),
            ):
                report = json.loads(
                    (tmp_path / f"screen_hgp20_mss8_{role}.json").read_text()
                )
                self.assertTrue(report["completed"])
                self.assertIsNone(report["failure"])
                self.assertEqual(report["node_options"], expected_options)
                self.assertEqual(report["turns_completed"], 1)
                self.assertEqual(report["observed_output_markers"], 1)
                self.assertEqual(report["missing_markers"], [])
                self.assertEqual(report["max_prompt_tokens_env"], 1_000_000)
                self.assertTrue(report["request_markers_in_provider_bodies"])
                self.assertTrue(report["response_markers_in_server_responses"])
                self.assertTrue(report["visible_marker_checks_ok"])
                self.assertEqual(report["tool_grants"], [])
                self.assertEqual(report["close"]["method"], "/exit")
                self.assertTrue(report["close"]["clean"])
                self.assertEqual(report["close"]["exit_status"], 0)
                self.assertIsNone(report["close"]["signal"])
                self.assertEqual(report["network"]["interfaces"], ["lo"])
                self.assertTrue(report["process_evidence"]["loader_has_options"])
                self.assertTrue(report["process_evidence"]["app_child_has_options"])
                self.assertEqual(
                    report["process_evidence"]["expected_node_options"],
                    expected_options,
                )
                self.assertTrue(report["no_forced_full_gc"])
                self.assertEqual(report["forced_full_gc_flags"], [])
                self.assertTrue(report["completion_checks"]["ok"])
                self.assertTrue(report["workspace"]["disposable_cleaned"])
                self.assertIn("host_load", report)
                assert_sanitized(json.dumps(report, sort_keys=True))


class SelectorTests(unittest.TestCase):
    def test_stored_selection_recomputes_identically(self):
        self.assertTrue(SELECTOR.is_file(), "build selector release binary first")
        with tempfile.TemporaryDirectory(
            prefix="j12-selector-test-", dir="/tmp/opencode"
        ) as tmp:
            out = Path(tmp) / "selection.json"
            proc = subprocess.run(
                [
                    str(SELECTOR),
                    "select",
                    "--criteria",
                    str(CRITERIA),
                    "--input",
                    str(RESULTS / "screening_runs.json"),
                    "--output",
                    str(out),
                ],
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(
                json.loads(out.read_text()),
                json.loads((RESULTS / "selection.json").read_text()),
            )
            assert_sanitized(out.read_text())

    def test_stored_final_evaluation_recomputes_identically(self):
        self.assertTrue(SELECTOR.is_file(), "build selector release binary first")
        with tempfile.TemporaryDirectory(
            prefix="j12-eval-test-", dir="/tmp/opencode"
        ) as tmp:
            out = Path(tmp) / "final_evaluation.json"
            proc = subprocess.run(
                [
                    str(SELECTOR),
                    "evaluate",
                    "--criteria",
                    str(CRITERIA),
                    "--input",
                    str(RESULTS / "final_runs.json"),
                    "--output",
                    str(out),
                ],
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(
                json.loads(out.read_text()),
                json.loads((RESULTS / "final_evaluation.json").read_text()),
            )
            assert_sanitized(out.read_text())

    def test_selector_rejects_criteria_mismatch(self):
        self.assertTrue(SELECTOR.is_file(), "build selector release binary first")
        with tempfile.TemporaryDirectory(
            prefix="j12-selector-neg-", dir="/tmp/opencode"
        ) as tmp:
            data = json.loads((RESULTS / "screening_runs.json").read_text())
            data["criteria_sha256"] = "0" * 64
            bad_input = Path(tmp) / "bad.json"
            bad_input.write_text(json.dumps(data))
            out = Path(tmp) / "out.json"
            proc = subprocess.run(
                [
                    str(SELECTOR),
                    "select",
                    "--criteria",
                    str(CRITERIA),
                    "--input",
                    str(bad_input),
                    "--output",
                    str(out),
                ],
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertFalse(out.exists())


class StoredEvidenceTests(unittest.TestCase):
    def test_stored_screening_selection_and_final_runs(self):
        criteria = json.loads(CRITERIA.read_text())
        criteria_sha = sha256_file(CRITERIA)
        screening = json.loads((RESULTS / "screening_runs.json").read_text())
        selection = json.loads((RESULTS / "selection.json").read_text())
        final_runs = json.loads((RESULTS / "final_runs.json").read_text())
        evaluation = json.loads((RESULTS / "final_evaluation.json").read_text())
        self.assertEqual(screening["criteria_sha256"], criteria_sha)
        self.assertEqual(selection["criteria_sha256"], criteria_sha)
        self.assertEqual(final_runs["criteria_sha256"], criteria_sha)
        self.assertEqual(evaluation["criteria_sha256"], criteria_sha)
        self.assertTrue(screening["all_runs_valid"])
        self.assertEqual(len(screening["runs"]), 14)
        for run in screening["runs"]:
            self.assertTrue(run["completion_checks"]["ok"], run["run_id"])
            self.assertFalse(run["timed_out"])
            self.assertEqual(run["observed_output_markers"], 20)
            self.assertEqual(run["missing_markers"], [])
            self.assertTrue(run["close"]["clean"])
            self.assertEqual(run["close"]["method"], "/exit")
            self.assertEqual(run["max_prompt_tokens_env"], 1_000_000)
            self.assertEqual(run["tool_grants"], [])
            self.assertTrue(run["no_forced_full_gc"])
            self.assertTrue(run["process_evidence"]["app_child_has_options"])
        self.assertEqual(selection["tier"], "tier1_meets_both_targets")
        self.assertEqual(selection["selected"]["name"], "hgp20_mss8")
        self.assertEqual(
            selection["selected"]["node_options"],
            ["--heap-growing-percent=20", "--max-semi-space-size=8"],
        )
        self.assertFalse(selection["constraints"]["native_ownership_claim"])
        self.assertFalse(selection["constraints"]["live_release_claim"])

        self.assertTrue(final_runs["all_runs_valid"])
        self.assertTrue(final_runs["package"]["unchanged"])
        self.assertEqual(len(final_runs["runs"]), 4)
        sequence = [
            (run["pair_id"], run["role"]) for run in final_runs["runs"]
        ]
        self.assertEqual(
            sequence,
            [
                ("pair1", "default"),
                ("pair1", "selected"),
                ("pair2", "selected"),
                ("pair2", "default"),
            ],
        )
        accounting_values = []
        for run in final_runs["runs"]:
            self.assertTrue(run["completion_checks"]["ok"], run["run_id"])
            self.assertEqual(run["turns_requested"], 100)
            self.assertEqual(run["turns_completed"], 100)
            self.assertEqual(run["observed_output_markers"], 100)
            self.assertEqual(run["missing_markers"], [])
            self.assertEqual(run["max_prompt_tokens_env"], 1_000_000)
            self.assertTrue(run["request_markers_in_provider_bodies"])
            self.assertTrue(run["response_markers_in_server_responses"])
            self.assertTrue(run["visible_marker_checks_ok"])
            counts = run["counts_distinct"]
            self.assertEqual(counts["turn_completion_request_count"], 100)
            self.assertEqual(counts["matched_completion_response_count"], 100)
            self.assertEqual(counts["extra_provider_request_count"], 1)
            self.assertEqual(counts["provider_request_count"], 101)
            self.assertEqual(counts["server_response_count"], 101)
            self.assertEqual(counts["provider_requests_without_completed_output"], 0)
            self.assertEqual(
                run["extra_provider_request_turns"][0]["turn"], 62
            )
            compaction = run["compaction"]
            self.assertTrue(compaction["observed"])
            self.assertTrue(compaction["detected_events"])
            self.assertEqual(
                compaction["event_counts"],
                {"session.compaction_start": 1, "session.compaction_complete": 1},
            )
            self.assertEqual(len(compaction["request_bytes_drop_events"]), 1)
            self.assertEqual(
                compaction["request_bytes_drop_events"][0]["turn"], 63
            )
            self.assertEqual(run["tool_grants"], [])
            self.assertFalse(run["workspace"]["trusted_folder_persisted"])
            self.assertTrue(run["workspace"]["workdir_unchanged"])
            self.assertTrue(run["workspace"]["disposable_cleaned"])
            self.assertEqual(run["close"]["method"], "/exit")
            self.assertTrue(run["close"]["clean"])
            self.assertEqual(run["close"]["exit_status"], 0)
            self.assertIsNone(run["close"]["signal"])
            self.assertEqual(run["network"]["interfaces"], ["lo"])
            self.assertTrue(run["process_evidence"]["loader_has_options"])
            self.assertTrue(run["process_evidence"]["app_child_has_options"])
            self.assertTrue(run["no_forced_full_gc"])
            self.assertEqual(run["forced_full_gc_flags"], [])
            accounting_values.append(json.dumps(run["accounting"], sort_keys=True))
        self.assertEqual(len(set(accounting_values)), 1)
        self.assertTrue(evaluation["checks"]["all_runs_valid"])
        self.assertTrue(evaluation["checks"]["all_clean_exit"])
        self.assertTrue(evaluation["checks"]["all_no_tool_grants"])
        self.assertTrue(evaluation["checks"]["compaction_observed_all"])
        self.assertTrue(evaluation["checks"]["accounting_identical"])
        self.assertTrue(evaluation["checks"]["target_memory_reduction_met"])
        self.assertFalse(evaluation["checks"]["target_latency_cap_met"])
        self.assertFalse(evaluation["checks"]["pass_targets"])
        self.assertGreaterEqual(
            evaluation["comparison"]["median_peak_pss_reduction_fraction"], 0.25
        )
        self.assertGreater(
            evaluation["comparison"]["median_added_elapsed_fraction"], 0.15
        )
        self.assertEqual(evaluation["pairs"][0]["observed_order"], ["default", "selected"])
        self.assertEqual(evaluation["pairs"][1]["observed_order"], ["selected", "default"])
        self.assertFalse(evaluation["constraints"]["native_ownership_claim"])
        self.assertFalse(evaluation["constraints"]["live_release_claim"])

    def test_all_results_sanitized_and_no_forced_gc(self):
        for path in sorted(RESULTS.iterdir()):
            if path.suffix in (".json", ".log"):
                assert_sanitized(path.read_text())
        criteria = json.loads(CRITERIA.read_text())
        forbidden = [
            item.lower()
            for item in criteria["constraints"]["forbidden_node_options_substrings"]
        ]
        for path in RESULTS.glob("*.json"):
            data = json.loads(path.read_text())
            text = json.dumps(data)
            for bad in ("global.gc(", "--expose-gc"):
                self.assertNotIn(bad, text, path.name)
        for run in json.loads((RESULTS / "screening_runs.json").read_text())["runs"]:
            for opt in run["node_options"]:
                for bad in forbidden:
                    self.assertNotIn(bad, opt.lower(), run["run_id"])
        for run in json.loads((RESULTS / "final_runs.json").read_text())["runs"]:
            for opt in run["node_options"]:
                for bad in forbidden:
                    self.assertNotIn(bad, opt.lower(), run["run_id"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
