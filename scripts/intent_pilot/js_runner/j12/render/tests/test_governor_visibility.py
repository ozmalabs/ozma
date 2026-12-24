#!/usr/bin/env python3
"""Offline tests for the forced-transition governor visibility followup.

They do not rebuild/edit the governor, do not spawn Copilot and do not write
raw terminal/log artifacts.  They cover forced numeric override validation,
stock-vs-forced environment construction, numeric-only stats analysis,
app-child activation/exit-restore gating, artifact privacy and separation
labels from default-policy tests.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

import governor_visibility_compare as gvc  # noqa: E402
import render_compare as rc  # noqa: E402


def complete_child_stats(**overrides) -> dict:
    stats = {
        "main_thread": 1,
        "worker_thread": 0,
        "addon_loaded": 1,
        "init_status": 1,
        "unsupported_engine": 0,
        "load_error": 0,
        "init_error": 0,
        "sample_errors": 0,
        "timer_unref": 1,
        "samples": 40,
        "high_triggers": 1,
        "low_restores": 0,
        "duty_restores": 0,
        "cooldown_blocks": 0,
        "cooldown_expirations": 0,
        "manual_restores": 0,
        "exit_restores": 1,
        "apply_on_ok": 1,
        "apply_off_ok": 1,
        "apply_failures": 0,
        "active_ms_total": 800,
        "max_active_ms": 800,
        "cooldown_ms_total": 0,
        "peak_pressure_bytes": 10485760,
        "peak_heap_used_bytes": 4194304,
        "peak_heap_total_bytes": 8388608,
        "peak_external_bytes": 1048576,
        "peak_anon_bytes": 10485760,
        "state": 0,
        "mode": 0,
        "enabled": 0,
        "high_bytes": gvc.FORCED_HIGH_MIB * 1024 * 1024,
        "low_bytes": gvc.FORCED_LOW_MIB * 1024 * 1024,
        "max_duty_ms": gvc.FORCED_MAX_DUTY_MS,
        "cooldown_ms": gvc.FORCED_COOLDOWN_MS,
        "interval_ms": gvc.FORCED_INTERVAL_MS,
    }
    stats.update(overrides)
    return stats


def records_with_parent_child(child_overrides=None, parent_overrides=None):
    parent = complete_child_stats(
        samples=45,
        high_triggers=1,
        apply_on_ok=1,
        **(parent_overrides or {}),
    )
    parent["pid"] = 1001
    parent["ppid"] = 900
    child = complete_child_stats(**(child_overrides or {}))
    child["pid"] = 1002
    child["ppid"] = 1001
    return [parent, child]


class TestForcedSettingsAndEnv(unittest.TestCase):
    def test_forced_numeric_settings_force_on_but_are_not_defaults(self):
        self.assertTrue(gvc.env_numeric_settings_valid())
        self.assertEqual(gvc.FORCED_HIGH_MIB, 1)
        self.assertEqual(gvc.FORCED_LOW_MIB, 0)
        self.assertGreater(gvc.FORCED_HIGH_MIB, gvc.FORCED_LOW_MIB)
        self.assertEqual(gvc.FORCED_INTERVAL_MS, 20)
        self.assertGreaterEqual(gvc.FORCED_MAX_DUTY_MS, 60000)
        for value in gvc.FORCED_ENV.values():
            self.assertIsInstance(value, str)
            self.assertTrue(value.isdigit())
        # Read-only sanity check that the defaults in the real preload differ
        # from the extreme compatibility overrides used here.
        preload_text = gvc.PRELOAD.read_text(encoding="utf-8")
        self.assertIn("OZMA_GOVERNOR_HIGH_MIB', 560", preload_text)
        self.assertIn("OZMA_GOVERNOR_LOW_MIB', 460", preload_text)
        self.assertIn("OZMA_GOVERNOR_MAX_DUTY_MS', 4000", preload_text)
        self.assertIn("OZMA_GOVERNOR_COOLDOWN_MS', 15000", preload_text)
        self.assertIn("OZMA_GOVERNOR_INTERVAL_MS', 250", preload_text)

    def test_stock_env_has_no_governor_vars_and_forced_has_only_numeric_ones(self):
        scratch = Path("scratch")
        home = Path("home")
        stats_dir = scratch / "stats"
        stock_env, stock_info = gvc.build_child_env(
            "stock", scratch, home, "http://127.0.0.1:1", stats_dir
        )
        self.assertFalse(stock_info["governor_numeric_env_present"])
        self.assertFalse(stock_info["governor_stats_dir_env_present"])
        self.assertEqual(stock_info["governor_forced_settings"], {})
        self.assertTrue(stock_info["allowlist_exact"])
        self.assertFalse(
            any(key.startswith("OZMA_GOVERNOR_") for key in stock_env)
        )
        forced_env, forced_info = gvc.build_child_env(
            "forced_governor", scratch, home, "http://127.0.0.1:1", stats_dir
        )
        self.assertTrue(forced_info["governor_numeric_env_present"])
        self.assertTrue(forced_info["governor_stats_dir_env_present"])
        self.assertTrue(forced_info["numeric_env_settings_all_numeric"])
        self.assertTrue(forced_info["forced_high_above_low"])
        self.assertTrue(forced_info["allowlist_exact"])
        for key, value in gvc.FORCED_ENV.items():
            self.assertEqual(forced_env[key], value)
        self.assertEqual(
            forced_env[gvc.FORCED_STATS_DIR_ENV], str(stats_dir)
        )
        extra = set(forced_env) - set(stock_env)
        self.assertEqual(
            extra, set(gvc.FORCED_ENV) | {gvc.FORCED_STATS_DIR_ENV}
        )
        self.assertTrue(forced_info["credentials_absent"])

    def test_unknown_arm_rejected(self):
        with self.assertRaises(ValueError):
            gvc.build_child_env(
                "other",
                Path("scratch"),
                Path("home"),
                "http://127.0.0.1:1",
                Path("stats"),
            )


class TestStatsAnalysisAndActivationGates(unittest.TestCase):
    def test_numeric_only_rejects_bool_string_none(self):
        self.assertTrue(gvc.numeric_value(0))
        self.assertTrue(gvc.numeric_value(1.5))
        self.assertFalse(gvc.numeric_value(True))
        self.assertFalse(gvc.numeric_value("1"))
        self.assertFalse(gvc.numeric_value(None))
        self.assertTrue(gvc.numeric_only({"a": 1, "b": 2.5}))
        self.assertFalse(gvc.numeric_only({"a": 1, "b": "2"}))
        self.assertFalse(gvc.numeric_only({}))

    def test_analyze_identifies_app_child_from_numeric_parent_child_pair(self):
        records = records_with_parent_child()
        summary = gvc.analyze_stats_records(records)
        self.assertEqual(summary["stats_files_written"], 2)
        self.assertEqual(summary["processes_with_stats"], 2)
        self.assertTrue(summary["all_values_numeric"])
        self.assertEqual(summary["parent_child_pairs"], 1)
        self.assertTrue(summary["child_coverage"])
        self.assertTrue(summary["child_ppid_matches_parent"])
        self.assertEqual(summary["app_child"]["samples"], 40)
        self.assertEqual(summary["loader_parent"]["samples"], 45)
        # Public selected stats omit dynamic PID/PPID identifiers.
        self.assertNotIn("pid", summary["app_child"])
        self.assertNotIn("ppid", summary["app_child"])
        self.assertNotIn("pid", summary["loader_parent"])

    def test_analyze_handles_missing_or_non_numeric_records(self):
        empty = gvc.analyze_stats_records([])
        self.assertEqual(empty["stats_files_written"], 0)
        self.assertFalse(empty["all_values_numeric"])
        self.assertFalse(empty["child_coverage"])
        only_parent = complete_child_stats()
        only_parent["pid"] = 1001
        only_parent["ppid"] = 900
        summary = gvc.analyze_stats_records([only_parent])
        self.assertFalse(summary["child_coverage"])
        self.assertEqual(summary["parent_child_pairs"], 0)
        bad = records_with_parent_child()
        bad[1]["samples"] = "many"
        self.assertFalse(gvc.analyze_stats_records(bad)["all_values_numeric"])

    def test_evaluate_forced_governor_passes_with_real_activation_and_exit_restore(self):
        records = records_with_parent_child()
        summary = gvc.analyze_stats_records(records)
        _, env_info = gvc.build_child_env(
            "forced_governor",
            Path("scratch"),
            Path("home"),
            "http://127.0.0.1:1",
            Path("scratch/stats"),
        )
        evaluation = gvc.evaluate_forced_governor(
            summary, env_info, True, True
        )
        self.assertTrue(
            evaluation["forced_transition_compatibility_verified"], evaluation
        )
        self.assertTrue(all(evaluation["checks"].values()))
        self.assertEqual(
            evaluation["real_activation_fields"]["apply_on_ok"], 1
        )
        self.assertEqual(
            evaluation["real_activation_fields"]["high_triggers"], 1
        )
        self.assertEqual(evaluation["restore_off_fields"]["mode"], 0)
        self.assertEqual(evaluation["restore_off_fields"]["exit_restores"], 1)

    def test_evaluate_rejects_missing_activation_or_unrestored_exit(self):
        _, env_info = gvc.build_child_env(
            "forced_governor",
            Path("scratch"),
            Path("home"),
            "http://127.0.0.1:1",
            Path("scratch/stats"),
        )
        cases = {
            "no_trigger": {"high_triggers": 0, "apply_on_ok": 1},
            "no_apply_on": {"high_triggers": 1, "apply_on_ok": 0},
            "zero_active": {"active_ms_total": 0, "max_active_ms": 0},
            "apply_failure": {"apply_failures": 1},
            "still_active": {"mode": 1, "state": 1, "enabled": 1},
            "no_exit_restore": {"exit_restores": 0, "apply_off_ok": 0},
            "wrong_config": {"high_bytes": 560 * 1024 * 1024, "low_bytes": 460 * 1024 * 1024},
            "not_loaded": {"addon_loaded": 0, "init_status": 0},
        }
        for name, overrides in cases.items():
            with self.subTest(case=name):
                records = records_with_parent_child(child_overrides=overrides)
                summary = gvc.analyze_stats_records(records)
                evaluation = gvc.evaluate_forced_governor(
                    summary, env_info, True, True
                )
                self.assertFalse(
                    evaluation["forced_transition_compatibility_verified"],
                    f"{name} unexpectedly passed: {evaluation}",
                )
        # A clean arm completion/exit is also required.
        summary = gvc.analyze_stats_records(records_with_parent_child())
        self.assertFalse(
            gvc.evaluate_forced_governor(
                summary, env_info, False, True
            )["forced_transition_compatibility_verified"]
        )
        self.assertFalse(
            gvc.evaluate_forced_governor(
                summary, env_info, True, False
            )["forced_transition_compatibility_verified"]
        )


class TestArtifactLabelsAndPrivacy(unittest.TestCase):
    def test_followup_report_is_separate_from_existing_render_evidence(self):
        self.assertNotEqual(
            gvc.DEFAULT_OUTPUT.resolve(),
            gvc.EXISTING_RENDER_REPORT.resolve(),
        )
        self.assertNotEqual(
            gvc.DEFAULT_OUTPUT.name, gvc.EXISTING_RENDER_REPORT.name
        )
        self.assertEqual(
            gvc.DEFAULT_OUTPUT.name,
            "governor_visibility_comparison.json",
        )
        self.assertTrue(gvc.PRELOAD.is_file())
        self.assertEqual(
            gvc.PRELOAD,
            (ROOT.parent / "governor" / "preload.cjs").resolve(),
        )

    def test_forced_transition_metadata_is_explicit(self):
        self.assertTrue(gvc.LIMITATIONS[0].startswith("Forced-transition compatibility only"))
        self.assertIn("NOT a default-policy", gvc.LIMITATIONS[0])
        # The followup labels are constants used in the report scope.
        source = Path(gvc.__file__).read_text(encoding="utf-8")
        self.assertIn('"test_kind": "forced-transition compatibility followup"', source)
        self.assertIn('"forced_transition_compatibility_only": True', source)
        self.assertIn('"separate_from_default_policy_tests": True', source)
        self.assertIn('"default_policy_evaluation": False', source)

    def test_sanitized_report_contains_no_paths_or_raw_content(self):
        private_path = "/" + "tmp/" + "j12-forced-secret/stats/governor-123.json"
        report = {
            "path": private_path,
            "nested": {"_display": ["secret transcript"]},
            "_internal": {"path": private_path},
            "kept": {"forced_transition_compatibility_only": True},
        }
        clean = rc.sanitize(report)
        blob = json.dumps(clean)
        self.assertNotIn("/" + "tmp/", blob)
        self.assertNotIn("secret transcript", blob)
        self.assertNotIn("_internal", blob)
        self.assertNotIn("_display", blob)
        self.assertTrue(clean["kept"]["forced_transition_compatibility_only"])


if __name__ == "__main__":
    unittest.main()
