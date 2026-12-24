#!/usr/bin/env python3
"""Tests for the independent single hgp50_mss8 650-turn long validation."""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
J12 = HERE.parent
SUSTAINED = J12 / "sustained"
SUSTAINED_PY = SUSTAINED / "sustained.py"
REFERENCE_DEFAULT = SUSTAINED / "results" / "sustained_default.json"
JS_RUNNER = J12.parent
PTY = JS_RUNNER / "session" / "newer" / "pty_engine24.py"
RESULTS = HERE / "results"
PLAN = HERE / "plan.json"
REPORT = RESULTS / "long_static_hgp50_mss8.json"
COMPARISON = RESULTS / "comparison.json"
LABEL = "independent_long_validation_hgp50_mss8"
OPTIONS = ["--heap-growing-percent=50", "--max-semi-space-size=8"]
SANITIZE_PATTERNS = (r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME=")


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def assert_sanitized(text: str) -> None:
    for pattern in SANITIZE_PATTERNS:
        if re.search(pattern, text):
            raise AssertionError(f"unsanitized pattern found: {pattern}")


def run_runner(args: list[str], timeout: int = 60) -> subprocess.CompletedProcess:
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    return subprocess.run(
        [sys.executable, "-B", str(HERE / "run_long_static.py"), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
        env=env,
    )


def row_index(fields: list[str], name: str) -> int:
    return fields.index(name)


def memory_metrics(report: dict) -> dict:
    fields = report["row_fields"]
    rows = report["rows"]
    last = rows[-1]
    return {
        "peak_pss_kib": max(r[row_index(fields, "pss_kib")] for r in rows),
        "peak_pss_anon_kib": max(r[row_index(fields, "pss_anon_kib")] for r in rows),
        "peak_pss_file_kib": max(r[row_index(fields, "pss_file_kib")] for r in rows),
        "peak_rss_kib": max(r[row_index(fields, "rss_kib")] for r in rows),
        "last_turn_pss_kib": last[row_index(fields, "pss_kib")],
        "last_turn_pss_anon_kib": last[row_index(fields, "pss_anon_kib")],
        "last_turn_pss_file_kib": last[row_index(fields, "pss_file_kib")],
        "last_turn_rss_kib": last[row_index(fields, "rss_kib")],
    }


class PlanAndPreflightTests(unittest.TestCase):
    def test_plan_frozen_and_reuses_dependencies_read_only(self):
        plan = json.loads(PLAN.read_text())
        freeze = json.loads((RESULTS / "plan_freeze.json").read_text())
        self.assertEqual(plan["schema"], "ozma-j12-long-static-plan-v1")
        self.assertEqual(plan["label"], LABEL)
        self.assertTrue(freeze["frozen_before_any_long_arm"])
        self.assertEqual(freeze["plan_sha256"], sha256_file(PLAN))
        self.assertEqual(sha256_file(RESULTS / "plan.json"), sha256_file(PLAN))
        self.assertEqual(freeze["label"], LABEL)
        self.assertEqual(plan["candidate"]["name"], "hgp50_mss8")
        self.assertEqual(plan["candidate"]["node_options"], OPTIONS)
        self.assertFalse(plan["candidate"]["other_candidates"])
        self.assertFalse(plan["candidate"]["tuning"])
        self.assertFalse(plan["workload"]["credentials"])
        self.assertFalse(plan["workload"]["tool_grants"])
        self.assertEqual(plan["workload"]["turns"], 650)
        self.assertEqual(plan["workload"]["lines_per_response"], 1000)
        self.assertEqual(plan["workload"]["max_prompt_tokens_env"], 1_000_000)
        self.assertEqual(plan["workload"]["arm_limit_s"], 4500)
        self.assertEqual(plan["workload"]["checkpoint_every"], 10)
        ref = plan["relationship_to_existing"]["reference_default"]
        self.assertFalse(ref["rerun_default"])
        self.assertEqual(ref["sha256"], sha256_file(REFERENCE_DEFAULT))
        self.assertEqual(
            plan["relationship_to_existing"]["sustained_py_sha256"],
            sha256_file(SUSTAINED_PY),
        )
        self.assertEqual(
            plan["relationship_to_existing"]["pty_engine24_sha256"],
            sha256_file(PTY),
        )
        manifest_sha = sha256_file(RESULTS / "sibling_files_before.json")
        self.assertEqual(
            plan["relationship_to_existing"]["sibling_manifest_sha256"],
            manifest_sha,
        )
        self.assertEqual(freeze["sibling_manifest_sha256"], manifest_sha)
        self.assertTrue(plan["constraints"]["one_long_run_only"])
        self.assertTrue(plan["constraints"]["no_default_rerun"])
        self.assertTrue(plan["constraints"]["no_other_candidates"])
        self.assertTrue(plan["constraints"]["no_forced_full_gc"])
        self.assertTrue(plan["constraints"]["no_native_ownership_claim"])
        self.assertTrue(plan["constraints"]["no_live_release_claim"])

    def test_reused_dependency_files_untouched(self):
        proc = run_runner(["--mode", "verify-siblings"])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        check = json.loads(proc.stdout)
        self.assertTrue(check["ok"])
        self.assertEqual(check["files_checked"], 3)
        self.assertEqual(check["missing"], [])
        self.assertEqual(check["mismatched"], [])
        manifest = json.loads((RESULTS / "sibling_files_before.json").read_text())
        self.assertEqual(
            manifest["files"]["j12/sustained/sustained.py"], sha256_file(SUSTAINED_PY)
        )
        self.assertEqual(
            manifest["files"]["j12/sustained/results/sustained_default.json"],
            sha256_file(REFERENCE_DEFAULT),
        )
        self.assertEqual(
            manifest["files"]["session/newer/pty_engine24.py"], sha256_file(PTY)
        )

    def test_preflight_flags_and_child_inheritance(self):
        report = json.loads((RESULTS / "preflight.json").read_text())
        self.assertEqual(report["label"], LABEL)
        self.assertEqual(report["candidate"]["name"], "hgp50_mss8")
        self.assertEqual(report["candidate"]["node_options"], OPTIONS)
        self.assertEqual(report["engine"]["runtime_version"], "v24.22.1")
        for flag in (
            "--heap-growing-percent",
            "--max-semi-space-size",
            "--optimize-for-size",
        ):
            self.assertTrue(report["flags_support"]["supported"][flag], flag)
        acceptance = report["runtime_acceptance"]
        self.assertEqual(acceptance["exit_status"], 0)
        self.assertTrue(acceptance["exec_argv_matches"])
        self.assertEqual(acceptance["node_options"], OPTIONS)
        self.assertTrue(report["invalid_flag_rejected"]["rejected"])
        inheritance = report["child_inheritance"]
        self.assertTrue(inheritance["child_inherited_options"])
        scripts = {e["script_basename"] for e in inheritance["entries"]}
        self.assertEqual(scripts, {"npm-loader.js", "index.js"})
        for entry in inheritance["entries"]:
            self.assertEqual(entry["node_options_present"], OPTIONS)
        self.assertTrue(report["node_options_allowlist"]["--max-semi-space-size=8"]["allowed"])
        self.assertFalse(report["node_options_allowlist"]["--heap-growing-percent=50"]["allowed"])
        self.assertTrue(report["integrity_after"]["package_unchanged"])
        self.assertTrue(report["integrity_after"]["pty_engine24_unchanged"])
        self.assertTrue(report["no_forced_full_gc"])
        self.assertTrue(report["sibling_files_unchanged_before"]["ok"])
        self.assertTrue(report["sibling_files_unchanged_after"]["ok"])
        assert_sanitized((RESULTS / "preflight.json").read_text())

    def test_network_isolation(self):
        proc = run_runner(["--mode", "net-check-only"])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        policy = json.loads(proc.stdout)
        self.assertEqual(policy["interfaces"], ["lo"])
        self.assertFalse(policy["default_route_present"])
        self.assertEqual(policy["loopback_connect"], "allowed")
        self.assertEqual(policy["external_connect"], "denied")


class StoredReportTests(unittest.TestCase):
    def test_long_report_correctness_memory_and_cleanup(self):
        report = json.loads(REPORT.read_text())
        default = json.loads(REFERENCE_DEFAULT.read_text())
        self.assertEqual(report["label"], LABEL)
        self.assertEqual(report["followup_plan_sha256"], sha256_file(PLAN))
        self.assertEqual(report["sustained_py_sha256"], sha256_file(SUSTAINED_PY))
        self.assertTrue(report["sustained_py_reused_read_only"])
        self.assertEqual(report["arm"], "hgp50_mss8")
        self.assertEqual(report["node_options"], OPTIONS)
        self.assertEqual(report["turns_requested"], 650)
        self.assertEqual(report["lines_per_response"], 1000)
        self.assertEqual(report["max_prompt_tokens_env"], 1_000_000)
        self.assertEqual(report["max_output_tokens_env"], 32000)
        self.assertEqual(report["arm_limit_seconds"], 4500.0)
        self.assertEqual(report["settle_s"], 0.02)
        self.assertTrue(report["completed"])
        self.assertFalse(report["timed_out"])
        self.assertIsNone(report["failure"])
        self.assertEqual(report["turns_completed"], 650)
        self.assertEqual(report["visible_markers_checked"], 650)
        self.assertEqual(report["observed_output_markers"], 650)
        self.assertTrue(report["all_visible_markers_seen"])
        self.assertEqual(report["missing_markers"], [])
        self.assertEqual(report["missing_marker_count"], 0)
        self.assertEqual(report["row_fields"], default["row_fields"])
        self.assertEqual(len(report["rows"]), 650)
        self.assertEqual(len(report["checkpoints"]), 65)
        self.assertEqual(
            [c["turn"] for c in report["checkpoints"]],
            list(range(9, 650, 10)),
        )
        for row in report["rows"]:
            turn = row[row_index(report["row_fields"], "turn")]
            self.assertEqual(
                row[row_index(report["row_fields"], "request_marker")],
                f"CTXMARK_{turn:04d}",
            )
            self.assertEqual(
                row[row_index(report["row_fields"], "response_marker")],
                f"ENDREPLY{turn:04d}",
            )
            self.assertEqual(
                row[row_index(report["row_fields"], "visible_marker")],
                f"ENDREPLY{turn:04d}",
            )
            self.assertTrue(row[row_index(report["row_fields"], "visible_ok")])
            self.assertTrue(row[row_index(report["row_fields"], "request_marker_in_body")])

        counts = report["counts_distinct"]
        self.assertEqual(counts["turn_completion_request_count"], 650)
        self.assertEqual(counts["matched_completion_response_count"], 650)
        self.assertEqual(counts["provider_request_count"], 651)
        self.assertEqual(counts["server_response_count"], 651)
        self.assertEqual(counts["extra_provider_request_count"], 1)
        self.assertEqual(counts["unaccounted_extra_provider_request_count"], 0)
        self.assertEqual(counts["auxiliary_count_tokens_request_count"], 0)
        self.assertTrue(counts["request_count_ok"])
        self.assertTrue(counts["response_count_ok"])
        self.assertTrue(counts["output_marker_count_ok"])
        self.assertEqual(report["extra_provider_request_count"], 1)
        self.assertEqual(report["extra_provider_request_turns"][0]["turn"], 62)
        self.assertEqual(report["unaccounted_extra_provider_request_count"], 0)

        compaction = report["compaction"]
        self.assertTrue(compaction["observed"])
        self.assertTrue(compaction["detected_events"])
        self.assertEqual(compaction["compaction_start_count"], 1)
        self.assertEqual(compaction["compaction_complete_count"], 1)
        self.assertEqual(compaction["compaction_event_count"], 2)
        self.assertIn("truncation_event_count", compaction)
        self.assertIsInstance(compaction["truncation_event_count"], int)
        self.assertEqual(
            compaction["event_counts"].get("session.compaction_start", 0), 1
        )
        self.assertEqual(
            compaction["event_counts"].get("session.compaction_complete", 0), 1
        )
        self.assertEqual(
            compaction["truncation_event_count"],
            compaction["event_counts"].get("session.truncation", 0),
        )
        self.assertEqual(compaction["truncation_event_count"], default["compaction"]["truncation_event_count"])
        self.assertEqual(report["compaction_extra_request_count"], 1)
        self.assertEqual(compaction["compaction_extra_requests"], 1)
        self.assertEqual(compaction["unaccounted_extra_requests"], 0)
        self.assertTrue(report["request_markers_in_provider_bodies"])
        self.assertTrue(report["response_markers_in_server_responses"])
        self.assertTrue(report["visible_marker_checks_ok"])
        self.assertEqual(report["fixture"]["issue_count"], 0)
        self.assertEqual(report["fixture"]["issues"], [])

        close = report["close"]
        self.assertEqual(close["method"], "/exit")
        self.assertTrue(close["clean"])
        self.assertEqual(close["exit_status"], 0)
        self.assertIsNone(close["signal"])
        workspace = report["workspace"]
        self.assertTrue(workspace["empty_at_start"])
        self.assertTrue(workspace["session_only_folder_confirmation"])
        self.assertTrue(workspace["workdir_unchanged"])
        self.assertFalse(workspace["trusted_folder_persisted"])
        self.assertTrue(workspace["disposable_cleaned"])
        self.assertFalse(report["partial_preserved"])
        self.assertEqual(report["tool_grants"], [])
        self.assertEqual(
            report["credentials"],
            {
                "github_token_env": False,
                "provider_api_key_env": False,
                "provider_bearer_token_env": False,
            },
        )
        network = report["network"]
        self.assertEqual(network["interfaces"], ["lo"])
        self.assertFalse(network["default_route_present"])
        self.assertEqual(network["external_connect"], "denied")
        self.assertEqual(network["loopback_connect"], "allowed")
        self.assertTrue(report["no_forced_full_gc"])
        self.assertTrue(report["never_reran_default"])
        self.assertTrue(report["no_other_candidates_or_tuning"])

        pins = report["pins"]
        self.assertEqual(pins["engine"]["runtime_version"], "v24.22.1")
        self.assertEqual(pins["package"]["version"], "1.0.63")
        self.assertEqual(
            pins["pty_engine24"]["sha256_before"],
            pins["pty_engine24"]["expected_sha256"],
        )
        after = report["integrity_after"]
        self.assertTrue(after["package_unchanged"])
        self.assertTrue(after["pty_engine24_unchanged"])
        self.assertEqual(
            after["engine_sha256_after"], pins["engine"]["sha256"]
        )
        self.assertTrue(report["sibling_files_unchanged_before"]["ok"])
        self.assertTrue(report["sibling_files_unchanged_after"]["ok"])
        self.assertTrue(report["completion_checks"]["ok"], report["completion_checks"])

        mem = memory_metrics(report)
        self.assertEqual(mem["peak_pss_kib"], report["peak_pss_kib"])
        self.assertEqual(mem["peak_rss_kib"], report["peak_rss_kib"])
        self.assertEqual(mem["last_turn_pss_kib"], report["last_turn_pss_kib"])
        self.assertGreater(mem["peak_pss_kib"], 0)
        self.assertGreater(mem["peak_pss_anon_kib"], 0)
        self.assertGreater(mem["peak_rss_kib"], 0)

        inheritance = report["app_child_flag_inheritance"]
        self.assertEqual(inheritance["expected_node_options"], OPTIONS)
        self.assertGreater(inheritance["sample_count"], 0)
        self.assertTrue(inheritance["all_samples_loader_has_options"])
        self.assertTrue(inheritance["all_samples_app_child_has_options"])
        self.assertTrue(inheritance["child_inherited_options"])
        scripts = {
            e["script_basename"]
            for e in inheritance["baseline_sample"]["entries"]
        }
        self.assertEqual(scripts, {"npm-loader.js", "index.js"})
        for entry in inheritance["baseline_sample"]["entries"]:
            self.assertEqual(entry["node_options_present"], OPTIONS)

        load = report["host_load"]
        self.assertGreater(load["sample_count"], 0)
        self.assertEqual(load["cpu_count"], os.cpu_count())
        for key in ("load1_min", "load1_median", "load1_max"):
            self.assertIsInstance(load[key], (int, float))
        self.assertEqual(len(load["samples"]), load["sample_count"])
        assert_sanitized(REPORT.read_text())

    def test_comparison_matches_existing_default_without_rerun(self):
        report = json.loads(REPORT.read_text())
        default = json.loads(REFERENCE_DEFAULT.read_text())
        comparison = json.loads(COMPARISON.read_text())
        self.assertEqual(comparison["schema"], "ozma-j12-long-static-comparison-v1")
        self.assertEqual(comparison["label"], LABEL)
        self.assertEqual(comparison["plan_sha256"], sha256_file(PLAN))
        self.assertEqual(
            comparison["frozen"]["reference_default_sha256"],
            sha256_file(REFERENCE_DEFAULT),
        )
        ref = comparison["reference_default"]
        self.assertFalse(ref["rerun_default"])
        self.assertEqual(ref["path"], "../sustained/results/sustained_default.json")
        self.assertEqual(ref["sha256"], sha256_file(REFERENCE_DEFAULT))
        self.assertTrue(default["completed"])
        self.assertEqual(default["turns_completed"], 650)
        self.assertEqual(comparison["candidate"]["node_options"], OPTIONS)
        self.assertEqual(comparison["candidate_report"]["arm"], "hgp50_mss8")
        self.assertTrue(comparison["candidate_report"]["completed"])
        self.assertTrue(comparison["constraints"]["no_default_rerun"])
        self.assertTrue(comparison["constraints"]["one_long_run_only"])
        self.assertTrue(comparison["constraints"]["no_other_candidates"])
        self.assertTrue(comparison["constraints"]["no_forced_full_gc"])
        self.assertTrue(comparison["constraints"]["no_native_ownership_claim"])
        self.assertTrue(comparison["constraints"]["no_live_release_claim"])

        d_mem = memory_metrics(default)
        c_mem = memory_metrics(report)
        for key, value in d_mem.items():
            self.assertEqual(comparison["memory"]["default"][key], value, key)
        for key in (
            "peak_pss_kib",
            "peak_pss_anon_kib",
            "peak_pss_file_kib",
            "peak_rss_kib",
            "last_turn_pss_kib",
            "last_turn_pss_anon_kib",
            "last_turn_rss_kib",
        ):
            self.assertEqual(comparison["memory"]["hgp50_mss8"][key], c_mem[key], key)
        delta = comparison["memory"]["delta_candidate_minus_default"]
        self.assertEqual(
            delta["peak_pss_kib_delta"],
            c_mem["peak_pss_kib"] - d_mem["peak_pss_kib"],
        )
        self.assertEqual(
            delta["peak_pss_anon_kib_delta"],
            c_mem["peak_pss_anon_kib"] - d_mem["peak_pss_anon_kib"],
        )
        self.assertEqual(
            delta["peak_rss_kib_delta"],
            c_mem["peak_rss_kib"] - d_mem["peak_rss_kib"],
        )
        self.assertAlmostEqual(
            delta["peak_pss_kib_percent"],
            round(
                (c_mem["peak_pss_kib"] - d_mem["peak_pss_kib"])
                / d_mem["peak_pss_kib"]
                * 100.0,
                3,
            ),
            places=3,
        )
        elapsed = comparison["elapsed"]
        self.assertEqual(elapsed["default_s"], default["elapsed_s"])
        self.assertEqual(elapsed["hgp50_mss8_s"], report["elapsed_s"])
        self.assertAlmostEqual(
            elapsed["delta_s"],
            round(report["elapsed_s"] - default["elapsed_s"], 3),
            places=3,
        )
        self.assertAlmostEqual(
            elapsed["percent"],
            round(
                (report["elapsed_s"] - default["elapsed_s"])
                / default["elapsed_s"]
                * 100.0,
                3,
            ),
            places=2,
        )

        same = comparison["same_turn_markers_bytes"]
        self.assertEqual(same["default_row_count"], 650)
        self.assertEqual(same["candidate_row_count"], 650)
        self.assertEqual(same["turns_compared"], 650)
        self.assertTrue(same["expected_650_turn_indices"])
        self.assertEqual(same["default_visible_markers"], 650)
        self.assertEqual(same["candidate_visible_markers"], 650)
        self.assertEqual(same["default_missing_markers"], [])
        self.assertEqual(same["candidate_missing_markers"], [])
        self.assertTrue(same["all_same_turn_markers_match"])
        self.assertEqual(same["marker_mismatch_turns"], [])
        self.assertTrue(same["request_markers_in_provider_bodies_default"])
        self.assertTrue(same["request_markers_in_provider_bodies_candidate"])
        self.assertTrue(same["response_markers_in_server_responses_default"])
        self.assertTrue(same["response_markers_in_server_responses_candidate"])
        # Recompute same-turn byte agreement independently from both reports.
        d_fields = default["row_fields"]
        c_fields = report["row_fields"]
        req_mismatch = 0
        resp_mismatch = 0
        for d_row, c_row in zip(default["rows"], report["rows"]):
            if (
                d_row[row_index(d_fields, "request_bytes")]
                != c_row[row_index(c_fields, "request_bytes")]
            ):
                req_mismatch += 1
            if (
                d_row[row_index(d_fields, "response_bytes")]
                != c_row[row_index(c_fields, "response_bytes")]
            ):
                resp_mismatch += 1
        self.assertEqual(same["request_bytes_matching_turn_count"], 650 - req_mismatch)
        self.assertEqual(same["request_bytes_identical_all_turns"], req_mismatch == 0)
        self.assertEqual(len(same["request_bytes_mismatch_turns"]), req_mismatch)
        self.assertEqual(same["response_bytes_matching_turn_count"], 650 - resp_mismatch)
        self.assertEqual(same["response_bytes_identical_all_turns"], resp_mismatch == 0)
        self.assertEqual(len(same["response_bytes_mismatch_turns"]), resp_mismatch)
        self.assertEqual(
            same["last_request_bytes_default"],
            default["request_response_evidence"]["last_request_bytes"],
        )
        self.assertEqual(
            same["last_request_bytes_candidate"],
            report["request_response_evidence"]["last_request_bytes"],
        )
        self.assertEqual(
            same["last_response_bytes_default"],
            default["request_response_evidence"]["last_response_bytes"],
        )
        self.assertEqual(
            same["last_response_bytes_candidate"],
            report["request_response_evidence"]["last_response_bytes"],
        )

        comp = comparison["compaction_truncation_separately"]
        self.assertEqual(comp["default"]["compaction_start_count"], 1)
        self.assertEqual(comp["default"]["compaction_complete_count"], 1)
        self.assertEqual(comp["default"]["compaction_event_count"], 2)
        self.assertEqual(
            comp["default"]["truncation_event_count"],
            default["compaction"]["truncation_event_count"],
        )
        self.assertEqual(comp["hgp50_mss8"]["compaction_start_count"], 1)
        self.assertEqual(comp["hgp50_mss8"]["compaction_complete_count"], 1)
        self.assertEqual(comp["hgp50_mss8"]["compaction_event_count"], 2)
        self.assertEqual(
            comp["hgp50_mss8"]["truncation_event_count"],
            report["compaction"]["truncation_event_count"],
        )
        self.assertTrue(comp["compaction_start_count_equal"])
        self.assertTrue(comp["compaction_complete_count_equal"])
        self.assertTrue(comp["compaction_event_count_equal"])
        self.assertTrue(comp["truncation_event_count_equal"])
        self.assertTrue(comp["event_counts_equal"])
        self.assertTrue(comp["compaction_associated_drops_equal"])
        self.assertTrue(comp["other_request_bytes_drops_equal"])
        self.assertTrue(comp["extra_request_accounting_equal"])

        inheritance = comparison["app_child_flag_inheritance"]
        self.assertTrue(inheritance["child_inherited_options"])
        self.assertTrue(inheritance["all_samples_app_child_has_options"])
        load = comparison["host_load"]
        self.assertGreater(load["sample_count"], 0)
        self.assertEqual(load["sample_count"], report["host_load"]["sample_count"])
        checks = comparison["correctness"]["checks"]
        for key, value in checks.items():
            self.assertTrue(value, key)
        self.assertTrue(comparison["correctness"]["all_candidate_checks_ok"])
        cleanup = comparison["cleanup"]
        self.assertTrue(cleanup["candidate_close"]["clean"])
        self.assertEqual(cleanup["candidate_close"]["method"], "/exit")
        self.assertTrue(cleanup["candidate_workspace"]["disposable_cleaned"])
        self.assertFalse(cleanup["candidate_workspace"]["trusted_folder_persisted"])
        self.assertTrue(cleanup["candidate_workspace"]["workdir_unchanged"])
        self.assertTrue(cleanup["sibling_files_before"]["ok"])
        self.assertTrue(cleanup["sibling_files_after"]["ok"])
        limits = " ".join(comparison["limitations"]).lower()
        self.assertIn("single", limits)
        self.assertIn("default was not rerun", limits)
        self.assertIn("concurrent", limits)
        self.assertIn("truncation", limits)
        assert_sanitized(COMPARISON.read_text())

    def test_all_results_and_readme_sanitized_and_no_forced_gc(self):
        for path in sorted(RESULTS.iterdir()):
            if path.suffix in (".json", ".log"):
                assert_sanitized(path.read_text())
        readme = HERE / "README.md"
        if readme.exists():
            assert_sanitized(readme.read_text())
        report = json.loads(REPORT.read_text())
        for option in report["node_options"]:
            low = option.lower()
            for bad in (
                "expose-gc",
                "gc-global",
                "stress-compaction",
                "full-gc",
                "gc-interval",
            ):
                self.assertNotIn(bad, low)
        text = REPORT.read_text()
        self.assertNotIn("global.gc(", text)
        self.assertNotIn("--expose-gc", text)


if __name__ == "__main__":
    unittest.main(verbosity=2)
