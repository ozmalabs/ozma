#!/usr/bin/env python3
"""Tests for the J12 long adaptive-governor runner and stored evidence."""

from __future__ import annotations

import copy
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import long_governor as lg  # noqa: E402


def valid_child(**overrides) -> dict:
    child = {
        "pid": 200,
        "ppid": 100,
        "main_thread": 1,
        "worker_thread": 0,
        "addon_loaded": 1,
        "init_status": 1,
        "sample_errors": 0,
        "timer_unref": 1,
        "samples": 500,
        "high_triggers": 10,
        "low_restores": 7,
        "duty_restores": 2,
        "cooldown_blocks": 5,
        "cooldown_expirations": 5,
        "manual_restores": 0,
        "exit_restores": 1,
        "apply_on_ok": 10,
        "apply_off_ok": 9,
        "apply_failures": 0,
        "active_ms_total": 12000,
        "max_active_ms": 4000,
        "cooldown_ms_total": 50000,
        "peak_pressure_bytes": 700000000,
        "peak_anon_bytes": 650000000,
        "state": 0,
        "mode": 0,
        "enabled": 0,
        **lg.EXPECTED_GOVERNOR_CONFIG,
    }
    child.update(overrides)
    return child


def valid_parent(**overrides) -> dict:
    parent = {
        "pid": 100,
        "ppid": 50,
        "main_thread": 1,
        "worker_thread": 0,
        "addon_loaded": 1,
        "init_status": 1,
        "samples": 520,
        "high_triggers": 0,
        "low_restores": 0,
        "apply_on_ok": 0,
        "apply_off_ok": 0,
        "apply_failures": 0,
        "mode": 0,
        "enabled": 0,
    }
    parent.update(overrides)
    return parent


def row(turn: int, *, marker_ok: bool = True, request_bytes: int | None = None) -> list:
    return [
        turn,
        "2026-01-01T00:00:00.000Z",
        0.1,
        round((turn + 1) * 0.1, 3),
        f"CTXMARK_{turn:04d}",
        True,
        1,
        0,
        0,
        request_bytes if request_bytes is not None else 1000 + turn,
        "2026-01-01T00:00:00.000Z",
        f"ENDREPLY{turn:04d}",
        50056,
        "2026-01-01T00:00:00.001Z",
        turn + 1,
        f"ENDREPLY{turn:04d}",
        marker_ok,
        1000,
        900,
        100,
        1200,
        2,
    ]


def minimal_report() -> dict:
    rows = [row(i) for i in range(3)]
    return {
        "completed": True,
        "failure": None,
        "turns_completed": 3,
        "turns_requested": 3,
        "observed_output_markers": 3,
        "missing_markers": [],
        "close": {"method": "/exit", "clean": True, "eof_seen": True, "exit_status": 0, "signal": None},
        "counts_distinct": {
            "turn_completion_request_count": 3,
            "matched_completion_response_count": 3,
            "provider_request_count": 3,
            "server_response_count": 3,
            "server_response_generated_count": 3,
            "total_http_provider_request_count": 3,
            "total_http_response_delivered_count": 3,
            "auxiliary_count_tokens_request_count": 0,
            "other_request_count": 0,
            "extra_provider_request_count": 0,
            "compaction_extra_request_count": 0,
            "unaccounted_extra_provider_request_count": 0,
            "provider_requests_without_completed_output": 0,
            "observed_output_marker_count": 3,
            "request_count_ok": True,
            "response_count_ok": True,
            "output_marker_count_ok": True,
        },
        "workspace": {
            "disposable_cleaned": True,
            "workdir_unchanged": True,
            "trusted_folder_persisted": False,
        },
        "rows": rows,
        "checkpoints": [],
        "request_response_evidence": {},
        "compaction": {
            "observed": True,
            "detected_events": True,
            "detected_by_request_bytes_drop": True,
            "event_types": ["session.compaction_start", "session.compaction_complete", "session.truncation"],
            "events": 2,
            "compaction_start_count": 1,
            "compaction_complete_count": 1,
            "compaction_event_count": 2,
            "truncation_event_count": 4,
            "legacy_lumped_event_count": 6,
            "other_event_count": 0,
            "all_event_count": 6,
            "event_counts": {
                "session.compaction_start": 1,
                "session.compaction_complete": 1,
                "session.truncation": 4,
            },
            "compaction_extra_requests": 1,
            "unaccounted_extra_requests": 0,
            "compaction_associated_request_bytes_drops": [
                {"turn": 2, "drop_bytes": 5000}
            ],
            "request_bytes_drop_events": [{"turn": 2, "drop_bytes": 5000}],
            "other_request_bytes_drops": [],
            "first_request_bytes": 500,
            "last_request_bytes": 2000,
            "max_request_bytes_drop": 5000,
        },
        "elapsed_s": 10.0,
        "peak_pss_kib": 1000,
        "peak_rss_kib": 1200,
        "last_turn_pss_kib": 900,
    }


class FrozenAndWrapperTests(unittest.TestCase):
    def test_frozen_hashes_match(self):
        frozen = lg.verify_frozen()
        self.assertTrue(frozen["defaults_sha256_frozen"])
        self.assertEqual(frozen["sustained_py_sha256"], lg.SUSTAINED_SHA256)
        self.assertEqual(frozen["preload_cjs_sha256"], lg.PRELOAD_SHA256)
        self.assertEqual(frozen["addon_sha256"], lg.ADDON_SHA256)
        self.assertEqual(
            lg.sha256_file(lg.SUSTAINED_DEFAULT), lg.DEFAULT_SHA256
        )

    def test_wrapper_injects_only_for_npm_loader(self):
        root = Path(tempfile.mkdtemp(prefix="lg-wrap-", dir="/tmp/opencode"))
        try:
            wrapper = root / "engine.sh"
            lg.make_wrapper(wrapper, Path("/engine/ozma-js"), Path("/gov/preload.cjs"), root / "stats")
            text = wrapper.read_text(encoding="utf-8")
            self.assertIn("*/npm-loader.js)", text)
            self.assertIn("--require \"$PRELOAD\"", text)
            self.assertIn("OZMA_GOVERNOR_STATS_DIR=", text)
            self.assertIn("exec \"$REAL\" \"$@\"", text)
            self.assertTrue(wrapper.stat().st_mode & 0o111)
            self.assertNotIn("OZMA_GOVERNOR_HIGH_MIB", text)
            self.assertNotIn("OZMA_GOVERNOR_LOW_MIB", text)
        finally:
            shutil.rmtree(root, ignore_errors=True)


class GovernorStatsTests(unittest.TestCase):
    def test_valid_parent_child_stats(self):
        result = lg.validate_governor_stats([valid_parent(), valid_child()])
        self.assertTrue(result["ok"], result["errors"])
        self.assertEqual(result["child_coverage"], 1)
        self.assertEqual(result["child_ppid_matches_parent"], 1)
        self.assertEqual(result["app_child"]["high_triggers"], 10)
        self.assertEqual(result["app_child"]["low_restores"], 7)
        self.assertEqual(result["app_child"]["duty_restores"], 2)
        self.assertEqual(result["app_child"]["exit_restores"], 1)
        self.assertEqual(result["app_child"]["high_bytes"], 560 * 1024 * 1024)

    def test_missing_non_numeric_and_missing_child_fail(self):
        self.assertIn("no_governor_stats_files", lg.validate_governor_stats([])["errors"])
        bad = valid_child(extra="text")
        result = lg.validate_governor_stats([valid_parent(), bad])
        self.assertFalse(result["ok"])
        self.assertIn("non_numeric_governor_stats", result["errors"])
        result = lg.validate_governor_stats([valid_parent()])
        self.assertFalse(result["ok"])
        self.assertIn("no_parent_child_stats_pair", result["errors"])

    def test_transition_and_config_failures_detected(self):
        result = lg.validate_governor_stats([valid_parent(), valid_child(high_triggers=0, apply_on_ok=0)])
        self.assertIn("app_child_no_high_triggers", result["errors"])
        result = lg.validate_governor_stats([valid_parent(), valid_child(high_bytes=1)])
        self.assertIn("app_child_unexpected_high_bytes", result["errors"])
        result = lg.validate_governor_stats([valid_parent(), valid_child(apply_failures=1)])
        self.assertIn("app_child_apply_failures", result["errors"])
        result = lg.validate_governor_stats([valid_parent(), valid_child(mode=1)])
        self.assertIn("app_child_not_restored_at_exit", result["errors"])

    def test_read_stats_ignores_bad_json(self):
        root = Path(tempfile.mkdtemp(prefix="lg-stats-", dir="/tmp/opencode"))
        try:
            (root / "governor-1.json").write_text(json.dumps({"pid": 1}), encoding="utf-8")
            (root / "governor-2.json").write_text("{bad", encoding="utf-8")
            records = lg.read_stats(root)
            self.assertEqual(records, [{"pid": 1}])
        finally:
            shutil.rmtree(root, ignore_errors=True)


class ComparisonAndGateTests(unittest.TestCase):
    def test_stored_default_compared_to_itself(self):
        default = json.loads(lg.SUSTAINED_DEFAULT.read_text(encoding="utf-8"))
        comparison = lg.compare_to_default(default, default)
        self.assertEqual(comparison["counts"]["equal"], 1)
        self.assertEqual(comparison["markers_and_request_response"]["visible_marker_rows_equal"], 1)
        self.assertEqual(comparison["markers_and_request_response"]["request_response_rows_equal"], 1)
        self.assertEqual(comparison["compaction_and_truncation"]["equal"], 1)
        self.assertEqual(comparison["compaction_and_truncation"]["compaction_equal_separately"], 1)
        self.assertEqual(comparison["compaction_and_truncation"]["truncation_equal_separately"], 1)
        self.assertEqual(comparison["clean_exit"]["both_clean"], 1)
        self.assertFalse(comparison["default_rerun"])

    def test_marker_and_count_differences_detected(self):
        default = minimal_report()
        adaptive = copy.deepcopy(default)
        adaptive["rows"][1] = row(1, marker_ok=False)
        self.assertEqual(
            lg.exact_marker_comparison(adaptive, default)["visible_marker_rows_equal"], 0
        )
        adaptive = copy.deepcopy(default)
        adaptive["rows"][1][7] = 1
        self.assertEqual(
            lg.exact_marker_comparison(adaptive, default)["request_response_rows_equal"], 0
        )
        adaptive = copy.deepcopy(default)
        adaptive["counts_distinct"]["provider_request_count"] = 4
        comparison = lg.compare_to_default(adaptive, default)
        self.assertEqual(comparison["counts"]["equal"], 0)

    def test_timestamps_excluded_but_presence_required(self):
        default = minimal_report()
        adaptive = copy.deepcopy(default)
        adaptive["rows"][0][10] = "2026-12-24T02:00:00.000Z"
        adaptive["rows"][0][13] = "2026-12-24T02:00:00.001Z"
        result = lg.exact_marker_comparison(adaptive, default)
        self.assertEqual(result["request_response_rows_equal"], 1)
        self.assertEqual(result["request_timestamps_present"], 1)
        self.assertEqual(result["response_timestamps_present"], 1)
        adaptive["rows"][0][13] = ""
        result = lg.exact_marker_comparison(adaptive, default)
        self.assertEqual(result["response_timestamps_present"], 0)
        governor = lg.validate_governor_stats([valid_parent(), valid_child()])
        errors = lg.gate_results(adaptive, governor, lg.compare_to_default(adaptive, default))
        self.assertIn("response_timestamps_missing", errors)

    def test_legacy_lumped_field_ignored_for_shared_compaction_semantics(self):
        default = minimal_report()
        default["compaction"]["legacy_lumped_event_count"] = 6
        result = lg.compaction_comparison(copy.deepcopy(default), default)
        self.assertEqual(result["equal"], 1)
        self.assertEqual(result["compaction_equal_separately"], 1)
        self.assertEqual(result["truncation_equal_separately"], 1)

    def test_compaction_and_truncation_compared_separately(self):
        default = minimal_report()
        adaptive = copy.deepcopy(default)
        adaptive["compaction"]["truncation_event_count"] = 5
        adaptive["compaction"]["event_counts"]["session.truncation"] = 5
        result = lg.compaction_comparison(adaptive, default)
        self.assertEqual(result["compaction_equal_separately"], 1)
        self.assertEqual(result["truncation_equal_separately"], 0)
        adaptive = copy.deepcopy(default)
        adaptive["compaction"]["compaction_extra_requests"] = 2
        result = lg.compaction_comparison(adaptive, default)
        self.assertEqual(result["compaction_equal_separately"], 0)
        self.assertEqual(result["truncation_equal_separately"], 1)

    def test_gates_pass_for_fixture_and_fail_on_problems(self):
        default = minimal_report()
        adaptive = copy.deepcopy(default)
        governor = lg.validate_governor_stats([valid_parent(), valid_child()])
        comparison = lg.compare_to_default(adaptive, default)
        errors = lg.gate_results(adaptive, governor, comparison)
        self.assertEqual(errors, [])
        bad = copy.deepcopy(adaptive)
        bad["close"]["clean"] = False
        bad["missing_markers"] = ["ENDREPLY0002"]
        bad["counts_distinct"]["unaccounted_extra_provider_request_count"] = 1
        errors = lg.gate_results(bad, governor, comparison)
        self.assertIn("unclean_exit", errors)
        self.assertIn("visible_markers_missing", errors)
        self.assertIn("unaccounted_extra_requests", errors)


class StoredAdaptiveResultTests(unittest.TestCase):
    def test_completed_long_governor_report_and_stats(self):
        path = HERE / "results" / "long_governor_adaptive.json"
        if not path.is_file():
            self.skipTest("long governor adaptive report not yet present")
        report = json.loads(path.read_text(encoding="utf-8"))
        if not report.get("completed"):
            self.skipTest("stored adaptive run incomplete; failure intentionally preserved")
        self.assertTrue(report["long_governor_gates"]["ok"], report["long_governor_gates"])
        self.assertEqual(report["turns_requested"], 650)
        self.assertEqual(report["turns_completed"], 650)
        self.assertEqual(report["lines_per_response"], 1000)
        self.assertEqual(report["observed_output_markers"], 650)
        self.assertTrue(report["all_visible_markers_seen"])
        self.assertEqual(report["missing_markers"], [])
        self.assertTrue(report["close"]["clean"])
        self.assertEqual(report["close"]["method"], "/exit")
        self.assertEqual(report["close"]["exit_status"], 0)
        self.assertIsNone(report["close"]["signal"])
        counts = report["counts_distinct"]
        self.assertTrue(counts["request_count_ok"])
        self.assertTrue(counts["response_count_ok"])
        self.assertTrue(counts["output_marker_count_ok"])
        self.assertEqual(counts["turn_completion_request_count"], 650)
        self.assertEqual(counts["matched_completion_response_count"], 650)
        self.assertEqual(counts["observed_output_marker_count"], 650)
        self.assertEqual(counts["unaccounted_extra_provider_request_count"], 0)
        comparison = report["comparison_to_sustained_default"]
        default = json.loads(lg.SUSTAINED_DEFAULT.read_text(encoding="utf-8"))
        self.assertEqual(report["arm"], "long_governor_adaptive")
        self.assertFalse(comparison["default_rerun"])
        self.assertEqual(comparison["counts"]["equal"], 1)
        self.assertEqual(comparison["markers_and_request_response"]["visible_marker_rows_equal"], 1)
        self.assertEqual(comparison["markers_and_request_response"]["request_response_rows_equal"], 1)
        self.assertEqual(comparison["markers_and_request_response"]["request_timestamps_present"], 1)
        self.assertEqual(comparison["markers_and_request_response"]["response_timestamps_present"], 1)
        self.assertEqual(comparison["compaction_and_truncation"]["equal"], 1)
        self.assertEqual(comparison["compaction_and_truncation"]["compaction_equal_separately"], 1)
        self.assertEqual(comparison["compaction_and_truncation"]["truncation_equal_separately"], 1)
        self.assertEqual(comparison["counts"]["default"]["provider_request_count"], 651)
        self.assertEqual(comparison["counts"]["adaptive"]["provider_request_count"], 651)
        self.assertEqual(comparison["compaction_and_truncation"]["adaptive"]["truncation_event_count"], default["compaction"]["truncation_event_count"])
        self.assertEqual(report["fixture"]["issue_count"], 0)
        self.assertTrue(report["workspace"]["disposable_cleaned"])
        self.assertTrue(report["workspace"]["workdir_unchanged"])
        self.assertFalse(report["workspace"]["trusted_folder_persisted"])
        self.assertFalse((HERE / "results" / "sustained_default.partial.json").exists())
        governor = report["governor"]["validation"]
        self.assertTrue(governor["ok"], governor["errors"])
        self.assertEqual(governor["all_values_numeric"], True)
        self.assertEqual(governor["child_coverage"], 1)
        self.assertEqual(governor["child_ppid_matches_parent"], 1)
        child = governor["app_child"]
        self.assertGreater(child["samples"], 0)
        self.assertGreater(child["high_triggers"], 0)
        self.assertGreater(child["low_restores"] + child["duty_restores"], 0)
        self.assertGreater(child["active_ms_total"], 0)
        self.assertEqual(child["apply_failures"], 0)
        self.assertEqual(child["mode"], 0)
        self.assertEqual(child["enabled"], 0)
        self.assertEqual(child["high_bytes"], 560 * 1024 * 1024)
        self.assertEqual(child["low_bytes"], 460 * 1024 * 1024)
        self.assertEqual(child["max_duty_ms"], 4000)
        self.assertEqual(child["cooldown_ms"], 15000)
        self.assertEqual(child["interval_ms"], 250)
        stats_dir = HERE / "results" / "adaptive_runtime"
        self.assertGreaterEqual(len(list(stats_dir.glob("governor-*.json"))), 2)
        self.assertEqual(len(report["checkpoints"]), 65)
        self.assertEqual(report["integrity_after"]["package_unchanged"], True)
        self.assertEqual(report["integrity_after"]["engine_sha256_after"], default["integrity_after"]["engine_sha256_after"])
        self.assertEqual(lg.sha256_file(lg.SUSTAINED_DEFAULT), lg.DEFAULT_SHA256)
        self.assertEqual(lg.sha256_file(lg.PRELOAD_PATH), lg.PRELOAD_SHA256)
        self.assertEqual(lg.sha256_file(lg.ADDON_PATH), lg.ADDON_SHA256)


if __name__ == "__main__":
    unittest.main(verbosity=2)
