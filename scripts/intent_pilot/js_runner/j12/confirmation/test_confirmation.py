#!/usr/bin/env python3
"""Tests for the independent same-snapshot 650-turn confirmation run."""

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
J12 = HERE.parent
JS_RUNNER = J12.parent
SUSTAINED_PY = J12 / "sustained" / "sustained.py"
PTY = JS_RUNNER / "session" / "newer" / "pty_engine24.py"
TIMELINE_BIN = J12 / "timeline" / "target" / "release" / "ozma-j12-timeline"
RESULTS = HERE / "results"
PLAN = HERE / "plan.json"
LABEL = "independent_static_confirmation_same_snapshot_hgp50_mss8_then_default"
ARMS = ["hgp50_mss8", "default"]
OPTIONS = {
    "hgp50_mss8": ["--heap-growing-percent=50", "--max-semi-space-size=8"],
    "default": [],
}
REPORTS = {
    "hgp50_mss8": RESULTS / "confirmation_hgp50_mss8.json",
    "default": RESULTS / "confirmation_default.json",
}
SANITIZE_PATTERNS = (r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME=")


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def assert_sanitized(text: str) -> None:
    for pattern in SANITIZE_PATTERNS:
        if re.search(pattern, text):
            raise AssertionError(f"unsanitized pattern found: {pattern}")


def run_runner(args: list[str], timeout: int = 120) -> subprocess.CompletedProcess:
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    return subprocess.run(
        [sys.executable, "-B", str(HERE / "run_confirmation.py"), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
        env=env,
    )


def row_index(fields: list[str], name: str) -> int:
    return fields.index(name)


def row_memory(report: dict, turn: int) -> dict:
    fields = report["row_fields"]
    row = report["rows"][turn]
    return {
        "pss_kib": row[row_index(fields, "pss_kib")],
        "pss_anon_kib": row[row_index(fields, "pss_anon_kib")],
        "pss_file_kib": row[row_index(fields, "pss_file_kib")],
        "rss_kib": row[row_index(fields, "rss_kib")],
        "processes": row[row_index(fields, "processes")],
    }


def sum_breakdown(entries: list[dict]) -> dict:
    return {
        "processes": len(entries),
        "pss_kib": sum(e["pss_kib"] for e in entries),
        "pss_anon_kib": sum(e["pss_anon_kib"] for e in entries),
        "pss_file_kib": sum(e["pss_file_kib"] for e in entries),
        "rss_kib": sum(e["rss_kib"] for e in entries),
    }


class PlanPinsPreflightTests(unittest.TestCase):
    def test_plan_frozen_predeclares_both_arms_and_preserves_pins(self):
        plan = json.loads(PLAN.read_text())
        freeze = json.loads((RESULTS / "plan_freeze.json").read_text())
        pins = json.loads((RESULTS / "pins_before.json").read_text())
        self.assertEqual(plan["schema"], "ozma-j12-confirmation-plan-v1")
        self.assertEqual(plan["label"], LABEL)
        self.assertEqual(plan["order"], ARMS)
        self.assertTrue(plan["sequential_reversed_order"])
        self.assertTrue(plan["predeclared_both_included"])
        self.assertTrue(plan["no_reroll"])
        self.assertFalse(plan["other_arms"])
        self.assertEqual([a["arm"] for a in plan["arms"]], ARMS)
        self.assertEqual(plan["arms"][0]["node_options"], OPTIONS["hgp50_mss8"])
        self.assertEqual(plan["arms"][1]["node_options"], [])
        self.assertEqual(plan["workload"]["turns"], 650)
        self.assertEqual(plan["workload"]["lines_per_response"], 1000)
        self.assertEqual(plan["workload"]["max_prompt_tokens_env"], 1_000_000)
        self.assertEqual(plan["workload"]["max_output_tokens_env"], 32000)
        self.assertEqual(plan["workload"]["arm_limit_s"], 4500)
        self.assertEqual(plan["workload"]["checkpoint_every"], 10)
        hook = plan["memory_hook"]
        self.assertTrue(hook["whole_tree_and_breakdown_same_snapshot"])
        self.assertTrue(hook["process_breakdown_hook_no_stale_reuse"])
        self.assertTrue(hook["breakdown_hook_requires_fresh_unconsumed_snapshot"])
        self.assertTrue(hook["timestamps_recorded"])
        self.assertTrue(hook["historical_results_not_rewritten"])
        self.assertTrue(freeze["frozen_before_any_confirmation_arm"])
        self.assertTrue(freeze["predeclared_both_included"])
        self.assertTrue(freeze["no_reroll"])
        self.assertEqual(freeze["plan_sha256"], sha256_file(PLAN))
        self.assertEqual(sha256_file(RESULTS / "plan.json"), sha256_file(PLAN))
        self.assertEqual(
            freeze["pins_manifest_sha256"], sha256_file(RESULTS / "pins_before.json")
        )
        self.assertEqual(plan["reuse"]["pins_manifest_sha256"], sha256_file(RESULTS / "pins_before.json"))
        self.assertGreaterEqual(pins["file_count"], 10)
        self.assertIn("j12/sustained/sustained.py", pins["files"])
        self.assertIn("j12/timeline/src/lib.rs", pins["files"])
        self.assertIn("j12/timeline/target/release/ozma-j12-timeline", pins["files"])
        self.assertEqual(
            pins["files"]["j12/sustained/sustained.py"], sha256_file(SUSTAINED_PY)
        )
        self.assertEqual(pins["files"]["session/newer/pty_engine24.py"], sha256_file(PTY))
        self.assertEqual(sha256_file(TIMELINE_BIN), pins["files"]["j12/timeline/target/release/ozma-j12-timeline"])
        self.assertTrue(plan["timeline_audit"]["no_gate_changes"])
        self.assertEqual(
            plan["timeline_audit"]["base_input"], "results/confirmation_hgp50_mss8.json"
        )
        self.assertEqual(
            plan["timeline_audit"]["comparison_input"], "results/confirmation_default.json"
        )
        self.assertTrue(plan["constraints"]["no_sibling_edits"])
        self.assertTrue(plan["constraints"]["no_commits"])
        self.assertTrue(plan["constraints"]["no_forced_full_gc"])
        self.assertTrue(plan["constraints"]["no_native_ownership_claim"])
        self.assertTrue(plan["constraints"]["no_live_release_claim"])
        proc = run_runner(["--mode", "verify-pins"])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        check = json.loads(proc.stdout)
        self.assertTrue(check["ok"])
        self.assertEqual(check["files_checked"], pins["file_count"])
        self.assertEqual(check["missing"], [])
        self.assertEqual(check["mismatched"], [])

    def test_preflight_flags_inheritance_and_network(self):
        report = json.loads((RESULTS / "preflight.json").read_text())
        self.assertEqual(report["label"], LABEL)
        self.assertEqual(report["order"], ARMS)
        self.assertEqual(report["arms"][0]["node_options"], OPTIONS["hgp50_mss8"])
        self.assertEqual(report["engine"]["runtime_version"], "v24.22.1")
        for flag in (
            "--heap-growing-percent",
            "--max-semi-space-size",
            "--optimize-for-size",
        ):
            self.assertTrue(report["flags_support"]["supported"][flag])
        acceptance = report["runtime_acceptance"]
        self.assertEqual(acceptance["exit_status"], 0)
        self.assertTrue(acceptance["exec_argv_matches"])
        self.assertEqual(acceptance["node_options"], OPTIONS["hgp50_mss8"])
        self.assertTrue(report["invalid_flag_rejected"]["rejected"])
        inheritance = report["child_inheritance"]
        self.assertTrue(inheritance["child_inherited_options"])
        scripts = {e["script_basename"] for e in inheritance["entries"]}
        self.assertEqual(scripts, {"npm-loader.js", "index.js"})
        for entry in inheritance["entries"]:
            self.assertEqual(entry["node_options_present"], OPTIONS["hgp50_mss8"])
        self.assertTrue(report["node_options_allowlist"]["--max-semi-space-size=8"]["allowed"])
        self.assertFalse(report["node_options_allowlist"]["--heap-growing-percent=50"]["allowed"])
        self.assertTrue(report["integrity_after"]["package_unchanged"])
        self.assertTrue(report["integrity_after"]["pty_engine24_unchanged"])
        self.assertTrue(report["pins_unchanged_before"]["ok"])
        self.assertTrue(report["pins_unchanged_after"]["ok"])
        self.assertTrue(report["no_forced_full_gc"])
        assert_sanitized((RESULTS / "preflight.json").read_text())

        proc = run_runner(["--mode", "net-check-only"])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        policy = json.loads(proc.stdout)
        self.assertEqual(policy["interfaces"], ["lo"])
        self.assertFalse(policy["default_route_present"])
        self.assertEqual(policy["loopback_connect"], "allowed")
        self.assertEqual(policy["external_connect"], "denied")


class ReportAndHookTests(unittest.TestCase):
    def test_both_new_reports_and_same_snapshot_hook(self):
        reports = {}
        for arm in ARMS:
            report = json.loads(REPORTS[arm].read_text())
            reports[arm] = report
            self.assertEqual(report["arm"], arm)
            self.assertEqual(report["node_options"], OPTIONS[arm])
            self.assertEqual(report["confirmation_label"], LABEL)
            self.assertEqual(report["confirmation_plan_sha256"], sha256_file(PLAN))
            self.assertEqual(report["confirmation_arm_order"], ARMS)
            self.assertTrue(report["sustained_py_reused_read_only"])
            self.assertTrue(report["historical_results_not_rewritten"])
            self.assertTrue(report["original_pins_preserved"])
            self.assertTrue(report["original_pins_unchanged_before"]["ok"])
            self.assertTrue(report["original_pins_unchanged_after"]["ok"])
            self.assertEqual(report["turns_requested"], 650)
            self.assertEqual(report["turns_completed"], 650)
            self.assertEqual(report["lines_per_response"], 1000)
            self.assertEqual(report["max_prompt_tokens_env"], 1_000_000)
            self.assertEqual(report["max_output_tokens_env"], 32000)
            self.assertEqual(report["arm_limit_seconds"], 4500.0)
            self.assertEqual(report["settle_s"], 0.02)
            self.assertTrue(report["completed"])
            self.assertFalse(report["timed_out"])
            self.assertIsNone(report["failure"])
            self.assertEqual(report["observed_output_markers"], 650)
            self.assertTrue(report["all_visible_markers_seen"])
            self.assertEqual(report["missing_markers"], [])
            self.assertEqual(len(report["rows"]), 650)
            self.assertEqual(len(report["checkpoints"]), 65)
            self.assertEqual(
                [cp["turn"] for cp in report["checkpoints"]],
                list(range(9, 650, 10)),
            )
            fields = report["row_fields"]
            for row in report["rows"]:
                turn = row[row_index(fields, "turn")]
                self.assertEqual(
                    row[row_index(fields, "request_marker")], f"CTXMARK_{turn:04d}"
                )
                self.assertEqual(
                    row[row_index(fields, "response_marker")], f"ENDREPLY{turn:04d}"
                )
                self.assertEqual(
                    row[row_index(fields, "visible_marker")], f"ENDREPLY{turn:04d}"
                )
                self.assertTrue(row[row_index(fields, "visible_ok")])
                self.assertTrue(row[row_index(fields, "request_marker_in_body")])
            counts = report["counts_distinct"]
            self.assertEqual(counts["provider_request_count"], 651)
            self.assertEqual(counts["server_response_count"], 651)
            self.assertEqual(counts["turn_completion_request_count"], 650)
            self.assertEqual(counts["matched_completion_response_count"], 650)
            self.assertEqual(counts["extra_provider_request_count"], 1)
            self.assertEqual(counts["unaccounted_extra_provider_request_count"], 0)
            self.assertEqual(counts["auxiliary_count_tokens_request_count"], 0)
            self.assertTrue(counts["request_count_ok"])
            self.assertTrue(counts["response_count_ok"])
            self.assertTrue(counts["output_marker_count_ok"])
            self.assertEqual(report["extra_provider_request_turns"][0]["turn"], 62)
            compaction = report["compaction"]
            self.assertTrue(compaction["observed"])
            self.assertEqual(compaction["compaction_start_count"], 1)
            self.assertEqual(compaction["compaction_complete_count"], 1)
            self.assertEqual(compaction["compaction_event_count"], 2)
            self.assertEqual(compaction["truncation_event_count"], 513)
            self.assertEqual(compaction["event_counts"]["session.truncation"], 513)
            self.assertEqual(report["compaction_extra_request_count"], 1)
            self.assertEqual(report["unaccounted_extra_provider_request_count"], 0)
            self.assertEqual(report["fixture"]["issue_count"], 0)
            self.assertEqual(report["close"]["method"], "/exit")
            self.assertTrue(report["close"]["clean"])
            self.assertEqual(report["close"]["exit_status"], 0)
            self.assertIsNone(report["close"]["signal"])
            self.assertTrue(report["workspace"]["disposable_cleaned"])
            self.assertTrue(report["workspace"]["workdir_unchanged"])
            self.assertFalse(report["workspace"]["trusted_folder_persisted"])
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
            self.assertFalse(report["network"]["default_route_present"])
            self.assertEqual(report["network"]["external_connect"], "denied")
            self.assertTrue(report["no_forced_full_gc"])
            self.assertTrue(report["completion_checks"]["ok"], report["completion_checks"])
            self.assertTrue(report["integrity_after"]["package_unchanged"])
            self.assertTrue(report["integrity_after"]["pty_engine24_unchanged"])
            self.assertEqual(
                report["integrity_after"]["engine_sha256_after"],
                report["pins"]["engine"]["sha256"],
            )

            hook = report["confirmation_memory_hook"]
            expected_generations = [1] + [cp["turn"] + 2 for cp in report["checkpoints"]]
            self.assertTrue(hook["all_ok"], hook)
            self.assertEqual(hook["whole_tree_calls"], 651)
            self.assertEqual(hook["process_breakdown_calls"], 66)
            self.assertEqual(hook["expected_generations"], expected_generations)
            self.assertEqual(hook["observed_breakdown_generations"], expected_generations)
            self.assertTrue(hook["baseline_totals_match_baseline_breakdown"])
            self.assertTrue(hook["all_checkpoint_totals_match_breakdown"])
            self.assertTrue(hook["all_checkpoint_totals_match_rows"])
            self.assertTrue(hook["all_totals_match_breakdown_sums"])
            self.assertTrue(hook["no_stale_snapshot_reuse"])
            self.assertTrue(hook["timestamps_ordered"])
            self.assertTrue(hook["capture_monotonic_ordered"])
            self.assertGreaterEqual(hook["max_breakdown_age_s"], 0.0)
            self.assertEqual(hook["child_flag_inheritance"], report["app_child_flag_inheritance"])

            # Independent recomputation from report data.
            baseline_sum = sum_breakdown(report["baseline_process_breakdown"])
            self.assertEqual(
                {k: report["baseline_memory"][k] for k in baseline_sum},
                baseline_sum,
            )
            for cp in report["checkpoints"]:
                bd_sum = sum_breakdown(cp["process_breakdown"])
                for key in ("processes", "pss_kib", "pss_anon_kib", "pss_file_kib", "rss_kib"):
                    self.assertEqual(cp[key], bd_sum[key], (arm, cp["turn"], key))
                self.assertEqual(row_memory(report, cp["turn"]), bd_sum)
                for entry in cp["process_breakdown"]:
                    self.assertEqual(
                        entry["pss_kib"], entry["pss_anon_kib"] + entry["pss_file_kib"]
                    )
                    self.assertGreaterEqual(entry["rss_kib"], entry["pss_kib"])
            for entry in report["baseline_process_breakdown"]:
                self.assertEqual(
                    entry["pss_kib"], entry["pss_anon_kib"] + entry["pss_file_kib"]
                )
                self.assertGreaterEqual(entry["rss_kib"], entry["pss_kib"])

            inheritance = report["app_child_flag_inheritance"]
            self.assertEqual(inheritance["expected_node_options"], OPTIONS[arm])
            self.assertEqual(inheritance["breakdown_sample_count"], 66)
            self.assertEqual(inheritance["whole_snapshot_count"], 651)
            self.assertEqual(inheritance["samples_with_loader"], 66)
            self.assertEqual(inheritance["samples_with_app_child"], 66)
            self.assertTrue(inheritance["all_samples_loader_has_options"])
            self.assertTrue(inheritance["all_samples_app_child_has_options"])
            self.assertTrue(inheritance["child_inherited_options"])
            self.assertEqual(
                {e["script_basename"] for e in inheritance["baseline_entries"]},
                {"npm-loader.js", "index.js"},
            )
            for entry in inheritance["baseline_entries"]:
                self.assertEqual(entry["node_options_present"], OPTIONS[arm])

            # Full hook sidecar evidence.
            sidecar = json.loads((RESULTS / f"memory_hook_{arm}.json").read_text())
            self.assertEqual(sidecar["label"], LABEL)
            self.assertEqual(sidecar["arm"], arm)
            self.assertEqual(sidecar["node_options"], OPTIONS[arm])
            self.assertEqual(sidecar["summary"], hook)
            self.assertEqual(sidecar["child_flag_inheritance"], inheritance)
            self.assertEqual(len(sidecar["whole_tree_events"]), 651)
            self.assertEqual(len(sidecar["breakdown_events"]), 66)
            self.assertEqual(
                [e["generation"] for e in sidecar["whole_tree_events"]],
                list(range(1, 652)),
            )
            consumed = [
                e["generation"]
                for e in sidecar["whole_tree_events"]
                if e["breakdown_consumed"]
            ]
            self.assertEqual(consumed, expected_generations)
            for idx, bd in enumerate(sidecar["breakdown_events"]):
                self.assertEqual(bd["generation"], expected_generations[idx])
                self.assertTrue(bd["totals_match_breakdown"])
                self.assertFalse(bd["stale_reuse"])
                self.assertGreaterEqual(bd["age_s"], 0.0)
                self.assertLessEqual(bd["captured_at_utc"], bd["breakdown_requested_at_utc"])
                self.assertEqual(bd["sums_from_breakdown"], bd["totals"])
                self.assertEqual(len(bd["breakdown"]), bd["processes"])
                if idx == 0:
                    self.assertEqual(bd["breakdown"], report["baseline_process_breakdown"])
                    self.assertEqual(bd["totals"], report["baseline_memory"])
                else:
                    cp = report["checkpoints"][idx - 1]
                    self.assertEqual(bd["breakdown"], cp["process_breakdown"])
            for event in sidecar["whole_tree_events"]:
                self.assertTrue(event["child_loader_ok"])
                self.assertTrue(event["child_app_ok"])
            assert_sanitized(REPORTS[arm].read_text())
            assert_sanitized((RESULTS / f"memory_hook_{arm}.json").read_text())

    def test_timeline_audit_and_summary(self):
        audit = json.loads((RESULTS / "timeline_audit.json").read_text())
        summary = json.loads((RESULTS / "confirmation_summary.json").read_text())
        self.assertEqual(audit["schema"], "ozma.j12.timeline.v1")
        self.assertEqual(audit["tool"], "ozma-j12-timeline")
        # Both new reports individually validate; strict paired comparison is
        # invalid due the observed one-turn truncation timing shift (turn 601
        # vs 602) preserved without reroll or gate changes.
        self.assertEqual(audit["status"], "invalid")
        self.assertTrue(audit["complete"])
        self.assertFalse(audit["valid"])
        self.assertFalse(audit["wins_claimed"])
        self.assertIsNone(audit["winner"])
        self.assertEqual(len(audit["reports"]), 2)
        labels = [r["label"] for r in audit["reports"]]
        self.assertEqual(
            labels, ["confirmation_hgp50_mss8.json", "confirmation_default.json"]
        )
        for report in audit["reports"]:
            self.assertEqual(report["status"], "valid")
            self.assertTrue(report["complete"])
            self.assertTrue(report["valid"])
            self.assertTrue(report["checks_ok"])
            self.assertEqual(report["mismatches"], [])
            self.assertEqual(report["missing_checks"], [])
            checks = report["checks"]
            self.assertTrue(checks["source_identity"]["ok"])
            self.assertTrue(checks["markers"]["ok"])
            self.assertTrue(checks["timeline_delivery"]["ok"])
            self.assertTrue(checks["compaction_and_truncations"]["ok"])
            self.assertTrue(checks["counts_and_accounting"]["ok"])
            self.assertTrue(checks["exit_and_integrity"]["ok"])
            self.assertTrue(checks["memory_samples"]["ok"])
            self.assertTrue(checks["per_100_turn_segments"]["ok"])
            self.assertTrue(checks["pss_sampled_integral"]["ok"])
            self.assertTrue(checks["memory_growth_after_turn_200"]["ok"])
            self.assertEqual(checks["timeline_delivery"]["entry_count"], 651)
            self.assertEqual(checks["timeline_delivery"]["completion_requests"], 650)
            self.assertEqual(checks["timeline_delivery"]["extra_requests"], 1)
            self.assertEqual(checks["compaction_and_truncations"]["recomputed_compaction_session_events"], 2)
            self.assertEqual(checks["compaction_and_truncations"]["recomputed_truncation_events"], 513)
            metrics = report["metrics"]
            self.assertEqual(report["checks"]["memory_samples"]["recomputed_peak_pss_kib"], metrics["peak_pss_kib"])
            self.assertEqual(report["checks"]["memory_samples"]["recomputed_peak_pss_anon_kib"], metrics["peak_pss_anon_kib"])
            self.assertEqual(report["checks"]["memory_samples"]["recomputed_peak_rss_kib"], metrics["peak_rss_kib"])
        self.assertEqual(len(audit["comparisons"]), 1)
        comp = audit["comparisons"][0]
        self.assertEqual(comp["baseline"], "confirmation_hgp50_mss8.json")
        self.assertEqual(comp["comparison"], "confirmation_default.json")
        self.assertEqual(comp["wins_claimed"], False)
        self.assertIsNone(comp["winner"])
        self.assertFalse(comp["matched"]["ok"])
        self.assertEqual(comp["matched"]["status"], "invalid")
        self.assertEqual(comp["matched"]["missing"], [])
        self.assertEqual(
            comp["matched"]["mismatches"],
            [
                "matched.compaction: request-byte drop events differ between reports",
                "matched.same_turn: turn 601 request_bytes baseline 3882731 != comparison 3937876",
                "matched.timeline: entry 602 differs between reports",
            ],
        )
        details = comp["matched"]["details"]
        self.assertTrue(details["workload_config_equal"])
        self.assertEqual(details["same_turn_turns_compared"], 650)
        self.assertEqual(details["marker_mismatch_turns"], [])
        self.assertEqual(details["response_bytes_mismatch_turns"], [])
        self.assertEqual(details["request_bytes_mismatch_turns"], [601])
        self.assertEqual(details["timeline_mismatch_entry_indices"], [602])
        self.assertFalse(details["same_turn_markers_and_bytes_equal"])
        self.assertFalse(details["compaction_and_truncation_equal"])
        self.assertFalse(details["timeline_entries_equal"])
        self.assertEqual(
            details["baseline_compaction_counts"],
            {
                "session.compaction_complete": 1,
                "session.compaction_start": 1,
                "session.truncation": 513,
            },
        )
        self.assertEqual(
            details["comparison_compaction_counts"],
            details["baseline_compaction_counts"],
        )
        self.assertEqual(comp["paired_deltas"]["status"], "valid")
        self.assertTrue(comp["paired_deltas"]["ok"])
        self.assertEqual(comp["paired_deltas"]["mismatches"], [])
        self.assertEqual(comp["paired_deltas"]["missing"], [])
        metrics = comp["paired_deltas"]["details"]["metrics"]
        self.assertEqual(metrics["elapsed_s"]["baseline"], 1080.698)
        self.assertEqual(metrics["elapsed_s"]["comparison"], 1054.165)
        self.assertEqual(metrics["peak_pss_kib"]["baseline"], 1698203)
        self.assertEqual(metrics["peak_pss_kib"]["comparison"], 2808478)
        self.assertEqual(metrics["peak_pss_anon_kib"]["baseline"], 1609080)
        self.assertEqual(metrics["peak_pss_anon_kib"]["comparison"], 2719580)
        self.assertEqual(metrics["peak_rss_kib"]["baseline"], 1745256)
        self.assertEqual(metrics["peak_rss_kib"]["comparison"], 2855208)
        # Re-run existing timeline binary read-only and compare parsed output.
        proc = subprocess.run(
            [str(TIMELINE_BIN), str(REPORTS["hgp50_mss8"]), str(REPORTS["default"])],
            capture_output=True,
            text=True,
            timeout=180,
            cwd=str(HERE),
        )
        self.assertEqual(proc.returncode, 1, proc.stderr)
        self.assertEqual(json.loads(proc.stdout), audit)

        self.assertEqual(summary["label"], LABEL)
        self.assertEqual(summary["plan_sha256"], sha256_file(PLAN))
        self.assertEqual(summary["order"], ARMS)
        self.assertTrue(summary["predeclared_both_included"])
        self.assertTrue(summary["no_reroll"])
        self.assertTrue(summary["pins_preserved"])
        self.assertTrue(summary["original_pins_unchanged_before"]["ok"])
        self.assertTrue(summary["original_pins_unchanged_after"]["ok"])
        self.assertEqual(
            summary["timeline_audit"]["status"], audit["status"]
        )
        self.assertEqual(summary["timeline_audit"]["valid"], audit["valid"])
        self.assertEqual(summary["timeline_audit"]["wins_claimed"], False)
        self.assertEqual(summary["timeline_audit"]["sha256"], sha256_file(RESULTS / "timeline_audit.json"))
        self.assertEqual(summary["reports"]["hgp50_mss8"]["sha256"], sha256_file(REPORTS["hgp50_mss8"]))
        self.assertEqual(summary["reports"]["default"]["sha256"], sha256_file(REPORTS["default"]))
        for arm in ARMS:
            report = json.loads(REPORTS[arm].read_text())
            entry = summary["reports"][arm]
            self.assertEqual(entry["completed"], True)
            self.assertEqual(entry["turns_completed"], 650)
            self.assertEqual(entry["observed_output_markers"], 650)
            self.assertEqual(entry["elapsed_s"], report["elapsed_s"])
            self.assertEqual(entry["memory"]["peak_pss_kib"], report["peak_pss_kib"])
            self.assertEqual(entry["memory"]["peak_rss_kib"], report["peak_rss_kib"])
            self.assertEqual(entry["compaction_start_count"], 1)
            self.assertEqual(entry["compaction_complete_count"], 1)
            self.assertEqual(entry["truncation_event_count"], 513)
            self.assertTrue(entry["completion_checks"]["ok"])
            self.assertTrue(entry["memory_hook"]["all_ok"])
            self.assertTrue(entry["child_inherited_options"])
            self.assertEqual(entry["tool_grants"], [])
            self.assertTrue(entry["no_forced_full_gc"])
        limits = " ".join(summary["limits"]).lower()
        for phrase in ("predeclared", "no reroll", "same per-process", "timeline", "single-run"):
            self.assertIn(phrase, limits)

    def test_all_results_sanitized_and_no_forced_gc(self):
        for path in sorted(RESULTS.iterdir()):
            if path.suffix in (".json", ".log"):
                assert_sanitized(path.read_text())
        readme = HERE / "README.md"
        if readme.exists():
            assert_sanitized(readme.read_text())
        for arm in ARMS:
            report = json.loads(REPORTS[arm].read_text())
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
            text = REPORTS[arm].read_text()
            self.assertNotIn("global.gc(", text)
            self.assertNotIn("--expose-gc", text)


if __name__ == "__main__":
    unittest.main(verbosity=2)
