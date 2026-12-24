#!/usr/bin/env python3
"""Tests for the independent predeclared hgp50_mss8 follow-up."""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PARENT = HERE.parent
JS_RUNNER = PARENT.parent.parent
RESULTS = HERE / "results"
PLAN = HERE / "plan.json"
CRITERIA = PARENT / "criteria.json"
SELECTOR = PARENT / "selector" / "target" / "release" / "j12-policy-select"
LABEL = "exploratory_post_screen_independent_of_primary_failed_selection"
SANITIZE_PATTERNS = (r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME=")


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def assert_sanitized(text: str) -> None:
    for pattern in SANITIZE_PATTERNS:
        if re.search(pattern, text):
            raise AssertionError(f"unsanitized pattern found: {pattern}")


def run_alternate(args: list[str], timeout: int = 60) -> subprocess.CompletedProcess:
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    return subprocess.run(
        [sys.executable, "-B", str(HERE / "run_alternate.py"), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
        env=env,
    )


def parent_manifest_check() -> dict:
    manifest = json.loads((RESULTS / "parent_files_before.json").read_text())
    alt = HERE.resolve()
    root = PARENT.resolve()
    current = {}
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        resolved = path.resolve()
        if resolved == alt or alt in resolved.parents:
            continue
        current[resolved.relative_to(root).as_posix()] = sha256_file(resolved)
    expected = manifest["policy_files"]
    missing = sorted(set(expected) - set(current))
    extra = sorted(set(current) - set(expected))
    mismatched = sorted(
        rel for rel in expected if rel in current and current[rel] != expected[rel]
    )
    external_mismatched = [
        rel
        for rel, digest in manifest.get("external_files", {}).items()
        if not (JS_RUNNER / rel).is_file()
        or sha256_file(JS_RUNNER / rel) != digest
    ]
    return {
        "ok": not missing and not extra and not mismatched and not external_mismatched,
        "missing": missing,
        "extra": extra,
        "mismatched": mismatched,
        "external_mismatched": external_mismatched,
        "checked": len(expected),
    }


class PlanAndPreservationTests(unittest.TestCase):
    def test_predeclared_plan_frozen_and_thresholds_match_parent(self):
        plan = json.loads(PLAN.read_text())
        freeze = json.loads((RESULTS / "plan_freeze.json").read_text())
        self.assertEqual(plan["schema"], "ozma-j12-policy-alternate-plan-v1")
        self.assertEqual(plan["label"], LABEL)
        self.assertTrue(plan["relationship_to_primary"]["independent_of_primary_failed_selection"])
        self.assertTrue(
            plan["relationship_to_primary"][
                "retain_primary_failed_result_and_all_files_untouched"
            ]
        )
        self.assertEqual(
            plan["candidate"]["name"], "hgp50_mss8"
        )
        self.assertEqual(
            plan["candidate"]["node_options"],
            ["--heap-growing-percent=50", "--max-semi-space-size=8"],
        )
        self.assertFalse(plan["candidate"]["tuning_after_results"])
        self.assertFalse(plan["candidate"]["further_candidates"])
        self.assertEqual(freeze["plan_sha256"], sha256_file(PLAN))
        self.assertEqual(sha256_file(RESULTS / "plan.json"), sha256_file(PLAN))
        self.assertTrue(freeze["frozen_before_any_alternate_arm"])
        self.assertEqual(freeze["label"], LABEL)
        manifest_sha = sha256_file(RESULTS / "parent_files_before.json")
        self.assertEqual(freeze["parent_manifest_sha256"], manifest_sha)

        criteria = json.loads(CRITERIA.read_text())
        self.assertEqual(
            freeze["parent_criteria_sha256"], sha256_file(CRITERIA)
        )
        self.assertEqual(
            plan["relationship_to_primary"]["parent_criteria_sha256"],
            sha256_file(CRITERIA),
        )
        method = plan["methodology"]
        final_cfg = criteria["final"]
        self.assertEqual(method["turns"], 100)
        self.assertEqual(method["lines_per_response"], 1000)
        self.assertEqual(method["max_prompt_tokens_env"], 1_000_000)
        self.assertEqual(method["sequence"], ["default", "selected", "selected", "default"])
        self.assertEqual(method["pairs"], final_cfg["pairs"])
        self.assertEqual(
            method["thresholds"]["target_peak_pss_reduction_fraction"],
            final_cfg["target_peak_pss_reduction_fraction"],
        )
        self.assertEqual(
            method["thresholds"]["max_added_elapsed_fraction"],
            final_cfg["max_added_elapsed_fraction"],
        )
        screening = {
            c["name"]: c["node_options"]
            for c in criteria["screening"]["candidates"]
        }
        self.assertEqual(screening["hgp50_mss8"], plan["candidate"]["node_options"])
        self.assertTrue(plan["constraints"]["no_forced_full_gc"])
        self.assertFalse(plan["constraints"]["native_ownership_claim"])
        self.assertFalse(plan["constraints"]["live_release_claim"])

    def test_initial_parent_files_and_primary_failed_result_untouched(self):
        check = parent_manifest_check()
        self.assertTrue(check["ok"], check)
        self.assertEqual(check["checked"], 695)
        self.assertEqual(check["missing"], [])
        self.assertEqual(check["extra"], [])
        self.assertEqual(check["mismatched"], [])
        self.assertEqual(check["external_mismatched"], [])
        proc = run_alternate(["--mode", "verify-parent"])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        parsed = json.loads(proc.stdout)
        self.assertTrue(parsed["ok"])
        self.assertEqual(parsed["policy_files_checked"], 695)

        primary_selection = json.loads((PARENT / "results" / "selection.json").read_text())
        primary_eval = json.loads((PARENT / "results" / "final_evaluation.json").read_text())
        self.assertEqual(primary_selection["selected"]["name"], "hgp20_mss8")
        self.assertEqual(primary_eval["checks"]["pass_targets"], False)
        self.assertTrue(primary_eval["checks"]["target_memory_reduction_met"])
        self.assertFalse(primary_eval["checks"]["target_latency_cap_met"])
        summary = json.loads((RESULTS / "followup_summary.json").read_text())
        self.assertEqual(
            summary["primary_failed_selection"]["primary_selection_sha256"],
            sha256_file(PARENT / "results" / "selection.json"),
        )
        self.assertEqual(
            summary["primary_failed_selection"]["primary_final_evaluation_sha256"],
            sha256_file(PARENT / "results" / "final_evaluation.json"),
        )
        self.assertTrue(summary["primary_failed_selection"]["preserved"])


class PreflightTests(unittest.TestCase):
    def test_alternate_preflight_flags_and_child_inheritance(self):
        report = json.loads((RESULTS / "preflight.json").read_text())
        self.assertEqual(report["label"], LABEL)
        self.assertTrue(report["followup_independent"])
        self.assertTrue(report["primary_result_preserved"])
        self.assertEqual(report["engine"]["runtime_version"], "v24.22.1")
        required = {
            "--heap-growing-percent",
            "--max-semi-space-size",
            "--optimize-for-size",
            "--min-semi-space-size",
            "--semi-space-growth-factor",
            "--max-old-space-size",
        }
        for flag in required:
            self.assertTrue(report["flags_support"]["supported"][flag], flag)
        acceptance = report["runtime_acceptance"]
        self.assertEqual(acceptance["exit_status"], 0)
        self.assertTrue(acceptance["exec_argv_matches"])
        self.assertEqual(
            acceptance["node_options"],
            ["--heap-growing-percent=50", "--max-semi-space-size=8"],
        )
        self.assertTrue(report["invalid_flag_rejected"]["rejected"])
        self.assertTrue(report["child_inheritance"]["child_inherited_options"])
        entries = report["child_inheritance"]["process_evidence"]["entries"]
        self.assertEqual(
            {e["script_basename"] for e in entries}, {"npm-loader.js", "index.js"}
        )
        for entry in entries:
            self.assertEqual(
                entry["node_options_present"],
                ["--heap-growing-percent=50", "--max-semi-space-size=8"],
            )
        self.assertEqual(
            report["node_options_allowlist"]["--max-semi-space-size=8"]["allowed"],
            True,
        )
        self.assertEqual(
            report["node_options_allowlist"]["--heap-growing-percent=50"]["allowed"],
            False,
        )
        self.assertTrue(report["package"]["unchanged"])
        self.assertTrue(report["package"]["engine"]["unchanged"])
        self.assertTrue(report["no_forced_full_gc"])
        self.assertTrue(report["parent_files_unchanged_before"]["ok"])
        self.assertTrue(report["parent_files_unchanged_after"]["ok"])
        assert_sanitized((RESULTS / "preflight.json").read_text())

    def test_alternate_network_isolation(self):
        proc = run_alternate(["--mode", "net-check-only"])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        policy = json.loads(proc.stdout)
        self.assertEqual(policy["interfaces"], ["lo"])
        self.assertFalse(policy["default_route_present"])
        self.assertEqual(policy["loopback_connect"], "allowed")
        self.assertEqual(policy["external_connect"], "denied")


class EvidenceAndEvaluationTests(unittest.TestCase):
    def test_stored_abba_runs_and_correctness(self):
        criteria_sha = sha256_file(CRITERIA)
        summary = json.loads((RESULTS / "final_runs.json").read_text())
        self.assertEqual(summary["schema"], "ozma-j12-policy-alternate-runs-v1")
        self.assertEqual(summary["label"], LABEL)
        self.assertTrue(summary["followup_independent"])
        self.assertTrue(summary["exploratory_post_screen"])
        self.assertTrue(summary["primary_result_preserved"])
        self.assertEqual(summary["plan_sha256"], sha256_file(PLAN))
        self.assertEqual(summary["criteria_sha256"], criteria_sha)
        self.assertEqual(summary["selected"]["name"], "hgp50_mss8")
        self.assertEqual(
            summary["selected"]["node_options"],
            ["--heap-growing-percent=50", "--max-semi-space-size=8"],
        )
        self.assertEqual(summary["default"]["node_options"], [])
        self.assertEqual(summary["turns_requested"], 100)
        self.assertEqual(summary["lines_per_response"], 1000)
        self.assertEqual(summary["max_prompt_tokens_env"], 1_000_000)
        self.assertTrue(summary["all_runs_valid"])
        self.assertTrue(summary["package"]["unchanged"])
        self.assertTrue(summary["parent_files_unchanged_before"]["ok"])
        self.assertTrue(summary["parent_files_unchanged_after"]["ok"])
        self.assertEqual(len(summary["runs"]), 4)
        sequence = [(r["pair_id"], r["role"]) for r in summary["runs"]]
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
        for run in summary["runs"]:
            self.assertTrue(run["completion_checks"]["ok"], run["run_id"])
            self.assertEqual(run["label"], LABEL)
            self.assertEqual(run["followup_plan_sha256"], sha256_file(PLAN))
            self.assertTrue(run["exploratory_post_screen"])
            self.assertTrue(run["primary_result_preserved"])
            self.assertEqual(run["parent_criteria_sha256"], criteria_sha)
            expected_options = (
                []
                if run["role"] == "default"
                else ["--heap-growing-percent=50", "--max-semi-space-size=8"]
            )
            self.assertEqual(run["node_options"], expected_options)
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
            self.assertEqual(run["extra_provider_request_turns"][0]["turn"], 62)
            compaction = run["compaction"]
            self.assertTrue(compaction["observed"])
            self.assertTrue(compaction["detected_events"])
            self.assertEqual(
                compaction["event_counts"],
                {"session.compaction_start": 1, "session.compaction_complete": 1},
            )
            self.assertEqual(
                compaction["request_bytes_drop_events"],
                [
                    {
                        "turn": 63,
                        "from_turn": 62,
                        "from_bytes": 3423708,
                        "to_bytes": 166563,
                        "drop_bytes": 3257145,
                    }
                ],
            )
            self.assertEqual(
                run["request_response_evidence"]["last_request_bytes"], 2124531
            )
            self.assertEqual(
                run["request_response_evidence"]["last_response_bytes"], 51056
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
            self.assertFalse(run["network"]["default_route_present"])
            self.assertEqual(run["network"]["external_connect"], "denied")
            self.assertTrue(run["process_evidence"]["loader_has_options"])
            self.assertTrue(run["process_evidence"]["app_child_has_options"])
            self.assertEqual(
                run["process_evidence"]["expected_node_options"], expected_options
            )
            self.assertTrue(run["no_forced_full_gc"])
            self.assertEqual(run["forced_full_gc_flags"], [])
            self.assertIn("host_load", run)
            self.assertIsNotNone(run["host_load"]["start"]["load1"])
            self.assertIsNotNone(run["host_load"]["end"]["load1"])
            accounting_values.append(json.dumps(run["accounting"], sort_keys=True))
        self.assertEqual(len(set(accounting_values)), 1)

    def test_rust_evaluation_recomputes_and_tracks_medians_and_pairs(self):
        self.assertTrue(SELECTOR.is_file(), "existing Rust selector binary missing")
        stored_eval = json.loads((RESULTS / "final_evaluation.json").read_text())
        with tempfile.TemporaryDirectory(
            prefix="j12-alt-eval-", dir="/tmp/opencode"
        ) as tmp:
            out = Path(tmp) / "evaluation.json"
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
                timeout=60,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(json.loads(out.read_text()), stored_eval)
        criteria = json.loads(CRITERIA.read_text())
        self.assertEqual(stored_eval["schema"], "ozma-j12-policy-final-evaluation-v1")
        self.assertEqual(stored_eval["criteria_sha256"], sha256_file(CRITERIA))
        self.assertEqual(stored_eval["selected_mode"]["name"], "hgp50_mss8")
        self.assertEqual(
            stored_eval["selected_mode"]["node_options"],
            ["--heap-growing-percent=50", "--max-semi-space-size=8"],
        )
        checks = stored_eval["checks"]
        self.assertEqual(
            checks["target_memory_reduction_fraction"],
            criteria["final"]["target_peak_pss_reduction_fraction"],
        )
        self.assertEqual(
            checks["max_added_elapsed_fraction"],
            criteria["final"]["max_added_elapsed_fraction"],
        )
        self.assertTrue(checks["all_runs_valid"])
        self.assertTrue(checks["all_clean_exit"])
        self.assertTrue(checks["all_no_tool_grants"])
        self.assertTrue(checks["compaction_observed_all"])
        self.assertTrue(checks["accounting_identical"])
        self.assertEqual(checks["accounting_mismatch_fields"], [])
        self.assertTrue(checks["target_memory_reduction_met"])
        self.assertTrue(checks["target_latency_cap_met"])
        self.assertTrue(checks["pass_targets"])
        comparison = stored_eval["comparison"]
        self.assertGreaterEqual(comparison["median_peak_pss_reduction_fraction"], 0.25)
        self.assertLessEqual(comparison["median_added_elapsed_fraction"], 0.15)
        pairs = stored_eval["pairs"]
        self.assertEqual(len(pairs), 2)
        self.assertEqual(pairs[0]["observed_order"], ["default", "selected"])
        self.assertEqual(pairs[1]["observed_order"], ["selected", "default"])
        for pair in pairs:
            self.assertTrue(pair["valid"])
            self.assertTrue(pair["order_matches"])
            self.assertIsNotNone(pair["peak_pss_ratio"])
            self.assertIsNotNone(pair["elapsed_ratio"])
        # Pair1 individually exceeded 15% elapsed while pair2 was below; the
        # frozen median evaluation passes both targets. Preserve both facts.
        self.assertGreater(pairs[0]["added_elapsed_fraction"], 0.15)
        self.assertLess(pairs[1]["added_elapsed_fraction"], 0.15)
        self.assertLessEqual(comparison["median_added_elapsed_fraction"], 0.15)
        default_med = stored_eval["default"]["peak_pss_kib_median"]
        selected_med = stored_eval["selected"]["peak_pss_kib_median"]
        self.assertAlmostEqual(
            1.0 - selected_med / default_med,
            comparison["median_peak_pss_reduction_fraction"],
            places=5,
        )
        default_t = stored_eval["default"]["elapsed_s_median"]
        selected_t = stored_eval["selected"]["elapsed_s_median"]
        self.assertAlmostEqual(
            selected_t / default_t - 1.0,
            comparison["median_added_elapsed_fraction"],
            places=5,
        )

    def test_followup_summary_label_and_sanitized_outputs(self):
        summary = json.loads((RESULTS / "followup_summary.json").read_text())
        evaluation = json.loads((RESULTS / "final_evaluation.json").read_text())
        self.assertEqual(summary["schema"], "ozma-j12-policy-alternate-summary-v1")
        self.assertEqual(summary["label"], LABEL)
        self.assertTrue(summary["followup_independent"])
        self.assertTrue(summary["exploratory_post_screen"])
        self.assertEqual(summary["candidate"]["name"], "hgp50_mss8")
        self.assertEqual(summary["correctness"], evaluation["checks"])
        self.assertEqual(summary["paired_differences"], evaluation["pairs"])
        self.assertEqual(summary["medians"]["default"], evaluation["default"])
        self.assertEqual(summary["medians"]["selected"], evaluation["selected"])
        self.assertEqual(
            summary["medians"]["comparison"], evaluation["comparison"]
        )
        self.assertEqual(
            summary["thresholds"]["target_peak_pss_reduction_fraction"], 0.25
        )
        self.assertEqual(summary["thresholds"]["max_added_elapsed_fraction"], 0.15)
        self.assertTrue(summary["correctness"]["pass_targets"])
        self.assertTrue(summary["parent_files_unchanged_before"]["ok"])
        self.assertTrue(summary["parent_files_unchanged_after"]["ok"])
        self.assertTrue(summary["primary_failed_selection"]["preserved"])
        self.assertTrue(summary["constraints"]["no_tuning"])
        self.assertTrue(summary["constraints"]["no_further_candidates"])
        self.assertFalse(summary["constraints"]["native_ownership_claim"])
        self.assertFalse(summary["constraints"]["live_release_claim"])
        self.assertIn("exploratory post-screen", summary["limits"][0].lower())

        # Frozen plan/input metadata and copy are excluded from runtime-output
        # sanitization; all result/evaluation/summary JSON and logs are checked.
        for path in sorted(RESULTS.iterdir()):
            if path.name in ("plan.json",):
                continue
            if path.suffix in (".json", ".log"):
                assert_sanitized(path.read_text())
        assert_sanitized((HERE / "README.md").read_text()) if (HERE / "README.md").exists() else None

        criteria = json.loads(CRITERIA.read_text())
        forbidden = [
            item.lower()
            for item in criteria["constraints"]["forbidden_node_options_substrings"]
        ]
        runs = json.loads((RESULTS / "final_runs.json").read_text())["runs"]
        for run in runs:
            for opt in run["node_options"]:
                for bad in forbidden:
                    self.assertNotIn(bad, opt.lower(), run["run_id"])
            self.assertNotIn("--expose-gc", " ".join(run["node_options"]))
        for path in RESULTS.glob("*.json"):
            if path.name == "plan.json":
                continue
            text = path.read_text()
            self.assertNotIn("global.gc(", text)
            self.assertNotIn("--expose-gc", text)


if __name__ == "__main__":
    unittest.main(verbosity=2)
