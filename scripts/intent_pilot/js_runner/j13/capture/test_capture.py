#!/usr/bin/env python3
"""Tests for J13 capture observer and four-arm instrumented runs."""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import hashlib
import http.client
import importlib.util
import json
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
J13 = HERE.parent
JS_RUNNER = J13.parent
CONFIRMATION_RUNNER = JS_RUNNER / "j12" / "confirmation" / "run_confirmation.py"
TIMELINE_BIN = (
    JS_RUNNER / "j12" / "timeline" / "target" / "release" / "ozma-j12-timeline"
)
RESULTS = HERE / "results"
PLAN = HERE / "plan.json"
ARMS = ["A1", "B1", "B2", "A2"]
ARM_OPTIONS = {
    "A1": [],
    "B1": ["--heap-growing-percent=50", "--max-semi-space-size=8"],
    "B2": ["--heap-growing-percent=50", "--max-semi-space-size=8"],
    "A2": [],
}
ARM_POLICY = {"A1": "default", "B1": "fixed", "B2": "fixed", "A2": "default"}
SANITIZE_PATTERNS = (r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME=")
FORBIDDEN_CONTEXT_STRINGS = (
    "generate a sample",
    "const record_",
    "CTXMARK_",
    "ENDREPLY",
    "Authorization",
    "Content-Type",
    "Content-Length",
)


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
        [sys.executable, "-B", str(HERE / "capture_runner.py"), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
        env=env,
    )


def load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def load_observer():
    return load_module("j13_capture_observer_test", HERE / "observer.py")


def load_confirmation():
    return load_module("j12_confirmation_readonly_test", CONFIRMATION_RUNNER)


def validate_context_sidecar(context: dict, expected_arm: str, expected_turns: int) -> None:
    self = unittest.TestCase()
    self.assertEqual(set(context.keys()), {"schema", "arm", "requests"})
    self.assertEqual(context["schema"], 1)
    self.assertEqual(context["arm"], expected_arm)
    requests = context["requests"]
    self.assertIsInstance(requests, list)
    self.assertGreater(len(requests), 0)
    for i, req in enumerate(requests):
        self.assertEqual(req["index"], i)
        self.assertIsInstance(req["index"], int)
        self.assertIsInstance(req["turn"], int)
        self.assertGreaterEqual(req["turn"], 0)
        self.assertLess(req["turn"], expected_turns)
        self.assertIsInstance(req["request_bytes"], int)
        self.assertGreater(req["request_bytes"], 0)
        self.assertIsInstance(req["input_tokens"], int)
        self.assertEqual(req["input_tokens"], max(1, req["request_bytes"] // 4))
        self.assertIsInstance(req["ok"], bool)
        self.assertIsInstance(req["messages"], list)
        self.assertGreater(len(req["messages"]), 0)
        for msg in req["messages"]:
            self.assertIn(msg["role"], ("user", "assistant", "other"))
            for key in ("prompt_ids", "reply_ids"):
                self.assertIsInstance(msg[key], list)
                for value in msg[key]:
                    self.assertIsInstance(value, int)
                    self.assertGreaterEqual(value, 0)
                    self.assertLess(value, expected_turns)
            self.assertIsInstance(msg["content_types"], dict)
            self.assertIsInstance(msg["content_chars"], int)
            self.assertIsInstance(msg["role_marker_conflict"], bool)
            for key in (
                "direct_prompt_ids",
                "direct_reply_ids",
                "quoted_prompt_ids",
                "quoted_reply_ids",
            ):
                self.assertIsInstance(msg[key], list)
        self.assertIsInstance(req["missing"], list)
        self.assertIsInstance(req["ambiguous"], list)
        self.assertIsInstance(req["content_type_counts"], dict)
        self.assertIsInstance(req["message_count"], int)
        self.assertEqual(req["message_count"], len(req["messages"]))
    # No raw body/text/header strings persisted anywhere in context.
    text = json.dumps(context, sort_keys=True)
    for needle in FORBIDDEN_CONTEXT_STRINGS:
        self.assertNotIn(needle, text)
    assert_sanitized(text)
    # No long free-text strings; only fixed short codes/roles/types.
    def walk(value):
        if isinstance(value, str):
            self.assertLessEqual(len(value), 64, value)
        elif isinstance(value, list):
            for item in value:
                walk(item)
        elif isinstance(value, dict):
            for key, item in value.items():
                self.assertLessEqual(len(str(key)), 64)
                walk(item)

    walk(context)


class ObserverUnitTests(unittest.TestCase):
    def test_json_message_markers_roles_quotes_and_system_exclusion(self):
        observer = load_observer()
        body = json.dumps(
            {
                "model": "claude-sonnet-4.6",
                "system": [
                    {
                        "type": "text",
                        "text": "system quote CTXMARK_0999 ENDREPLY0998",
                    }
                ],
                "messages": [
                    {
                        "role": "user",
                        "content": [
                            {"type": "text", "text": "CTXMARK_0001 generate a sample"},
                            {"type": "text", "text": "CTXMARK_0001 again"},
                        ],
                    },
                    {
                        "role": "assistant",
                        "content": [
                            {"type": "text", "text": "ENDREPLY0001"},
                            {"type": "text", "text": "quoted CTXMARK_0002"},
                        ],
                    },
                    {
                        "role": "user",
                        "content": "quoted ENDREPLY0001 and CTXMARK_0003",
                    },
                    {
                        "role": "tool",
                        "content": [{"type": "tool_result", "content": "ENDREPLY0003"}],
                    },
                ],
            }
        ).encode()
        obs = observer.parse_request_body(body)
        self.assertTrue(obs["ok"])
        self.assertEqual(obs["missing"], [])
        self.assertEqual(obs["input_tokens"], max(1, len(body) // 4))
        self.assertTrue(obs["system_present"])
        self.assertEqual(obs["excluded_system_marker_count"], 2)
        self.assertEqual(obs["raw_only_marker_count"], 2)
        self.assertIn("system_markers_excluded", obs["ambiguous"])
        self.assertIn("markers_outside_json_messages", obs["ambiguous"])
        self.assertIn("markers_outside_direct_roles", obs["ambiguous"])
        self.assertEqual(len(obs["messages"]), 4)
        user0, assistant1, user2, other3 = obs["messages"]
        self.assertEqual(user0["role"], "user")
        self.assertEqual(user0["prompt_ids"], [1, 1])
        self.assertEqual(user0["reply_ids"], [])
        self.assertEqual(user0["direct_prompt_ids"], [1, 1])
        self.assertEqual(user0["quoted_reply_ids"], [])
        self.assertEqual(user0["content_types"], {"text": 2})
        self.assertEqual(assistant1["role"], "assistant")
        self.assertEqual(assistant1["prompt_ids"], [2])
        self.assertEqual(assistant1["reply_ids"], [1])
        self.assertEqual(assistant1["quoted_prompt_ids"], [2])
        self.assertEqual(assistant1["direct_reply_ids"], [1])
        self.assertTrue(assistant1["role_marker_conflict"])
        self.assertEqual(user2["role"], "user")
        self.assertEqual(user2["prompt_ids"], [3])
        self.assertEqual(user2["reply_ids"], [1])
        self.assertEqual(user2["quoted_reply_ids"], [1])
        self.assertTrue(user2["role_marker_conflict"])
        self.assertEqual(other3["role"], "other")
        self.assertEqual(other3["reply_ids"], [3])
        self.assertEqual(other3["quoted_reply_ids"], [3])
        self.assertEqual(other3["content_types"], {"tool_result": 1})
        self.assertEqual(obs["content_type_counts"], {"text": 5, "tool_result": 1})
        self.assertEqual(obs["role_marker_conflict_count"], 3)
        # No raw text/body persisted in observation (short field/type names
        # such as quoted_prompt_ids and tool_result are allowed).
        text = json.dumps(obs, sort_keys=True)
        for needle in (
            "generate a sample",
            "system quote",
            "quoted CTXMARK",
            "quoted ENDREPLY",
            "again",
        ):
            self.assertNotIn(needle, text)

    def test_malformed_and_turn_consistency_evidence(self):
        observer = load_observer()
        bad = observer.parse_request_body(b'{"messages": [not json')
        self.assertFalse(bad["ok"])
        self.assertEqual(bad["missing"], ["json_decode_error"])
        self.assertEqual(bad["messages"], [])
        self.assertNotIn("not json", json.dumps(bad))
        body = json.dumps(
            {
                "messages": [
                    {"role": "user", "content": "CTXMARK_0005 generate a sample"}
                ]
            }
        ).encode()
        obs = observer.parse_request_body(body)
        self.assertTrue(obs["ok"])
        final_ok = observer.finalize_observation(obs, 5)
        self.assertTrue(final_ok["ok"])
        self.assertEqual(final_ok["missing"], [])
        final_missing = observer.finalize_observation(obs, 6)
        self.assertFalse(final_missing["ok"])
        self.assertIn("turn_marker_missing_from_json_messages", final_missing["missing"])
        final_none = observer.finalize_observation(obs, None)
        self.assertFalse(final_none["ok"])
        self.assertIn("turn_missing", final_none["missing"])
        quoted_body = json.dumps(
            {
                "messages": [
                    {"role": "assistant", "content": "CTXMARK_0005 quoted"}
                ]
            }
        ).encode()
        quoted = observer.finalize_observation(
            observer.parse_request_body(quoted_body), 5
        )
        self.assertTrue(quoted["ok"])
        self.assertIn("turn_marker_not_in_direct_user_role", quoted["ambiguous"])
        self.assertIn("markers_outside_direct_roles", quoted["ambiguous"])

    def test_observer_preserves_response_bytes_usage_and_history(self):
        observer = load_observer()
        confirmation = load_confirmation()
        sustained = confirmation.load_sustained()
        bodies = []
        for turn in (0, 1):
            messages = []
            for prev in range(turn):
                messages.append(
                    {"role": "user", "content": f"CTXMARK_{prev:04d} generate a sample"}
                )
                messages.append(
                    {
                        "role": "assistant",
                        "content": [
                            {
                                "type": "text",
                                "text": sustained.pty_engine24.synthetic_reply(prev, 3),
                            }
                        ],
                    }
                )
            messages.append(
                {"role": "user", "content": f"CTXMARK_{turn:04d} generate a sample"}
            )
            bodies.append(
                json.dumps(
                    {
                        "model": "claude-sonnet-4.6",
                        "stream": True,
                        "messages": messages,
                    }
                ).encode()
            )

        def post(port: int, body: bytes):
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
            try:
                conn.request(
                    "POST",
                    "/v1/messages",
                    body=body,
                    headers={
                        "Content-Type": "application/json",
                        "Content-Length": str(len(body)),
                    },
                )
                resp = conn.getresponse()
                data = resp.read()
                headers = {
                    "status": resp.status,
                    "content-type": resp.getheader("Content-Type"),
                    "content-length": resp.getheader("Content-Length"),
                }
                return headers, data
            finally:
                conn.close()

        with sustained.model_server(3) as original_server:
            original_results = [
                post(original_server.server_port, body) for body in bodies
            ]
            original_history = [dict(item) for item in original_server.history]
        state = observer.ObserverState("T1")
        observing_server_cm = observer.make_observing_model_server(sustained, state)
        with observing_server_cm(3) as observing_server:
            observing_results = [
                post(observing_server.server_port, body) for body in bodies
            ]
            observing_history = [dict(item) for item in observing_server.history]
        self.assertEqual(observing_results, original_results)
        self.assertEqual(len(observing_history), len(original_history))
        compare_keys = (
            "path",
            "kind",
            "request_bytes",
            "request_markers_in_body",
            "request_marker",
            "request_marker_in_body",
            "last_turn",
            "stream_requested",
            "response_marker",
            "response_bytes",
            "response_generated",
            "response_delivered",
            "response_status",
            "error",
        )
        for orig, obs in zip(original_history, observing_history):
            for key in compare_keys:
                self.assertEqual(obs.get(key), orig.get(key), key)
        sidecar = state.sidecar()
        self.assertEqual(sidecar["schema"], 1)
        self.assertEqual(sidecar["arm"], "T1")
        self.assertEqual(len(sidecar["requests"]), 2)
        for i, (req, body) in enumerate(zip(sidecar["requests"], bodies)):
            self.assertEqual(req["index"], i)
            self.assertEqual(req["turn"], i)
            self.assertEqual(req["request_bytes"], len(body))
            self.assertEqual(req["input_tokens"], max(1, len(body) // 4))
            self.assertTrue(req["ok"])
            self.assertEqual(req["messages"][-1]["role"], "user")
            self.assertEqual(req["messages"][-1]["prompt_ids"], [i])


class PlanPinsSmokeTests(unittest.TestCase):
    def test_plan_frozen_pins_and_preflight(self):
        plan = json.loads(PLAN.read_text())
        freeze = json.loads((RESULTS / "plan_freeze.json").read_text())
        self.assertEqual(plan["schema"], "ozma-j13-capture-plan-v1")
        self.assertEqual(plan["order"], ARMS)
        self.assertTrue(plan["predeclared_all_four_included"])
        self.assertTrue(plan["no_rerolls"])
        self.assertTrue(plan["no_exclusions"])
        self.assertTrue(plan["preserve_incomplete_arms"])
        self.assertTrue(plan["smoke"]["required_before_full"])
        self.assertEqual(plan["smoke"]["turns"], 70)
        self.assertTrue(plan["observer"]["in_memory_only"])
        self.assertTrue(plan["observer"]["no_body_persistence"])
        self.assertTrue(plan["constraints"]["diagnostic_instrumentation_disqualifies_performance_comparisons"])
        self.assertTrue(freeze["frozen_before_smoke_and_arms"])
        self.assertEqual(freeze["plan_sha256"], sha256_file(PLAN))
        self.assertEqual(sha256_file(RESULTS / "plan.json"), sha256_file(PLAN))
        self.assertEqual(
            freeze["pins_manifest_sha256"], sha256_file(RESULTS / "pins_before.json")
        )
        self.assertEqual(
            plan["reuse"]["pins_manifest_sha256"], sha256_file(RESULTS / "pins_before.json")
        )
        proc = run_runner(["--mode", "verify-pins"])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        pins = json.loads(proc.stdout)
        self.assertTrue(pins["ok"])
        self.assertEqual(pins["files_checked"], 28)
        self.assertEqual(pins["missing"], [])
        self.assertEqual(pins["mismatched"], [])
        preflight = json.loads((RESULTS / "preflight.json").read_text())
        self.assertEqual(preflight["order"], ARMS)
        self.assertTrue(preflight["runtime_acceptance_fixed"]["exec_argv_matches"])
        self.assertTrue(preflight["child_inheritance_fixed"]["child_inherited_options"])
        self.assertTrue(preflight["child_inheritance_default"]["child_inherited_options"])
        self.assertTrue(preflight["invalid_flag_rejected"]["rejected"])
        self.assertTrue(preflight["integrity_after"]["package_unchanged"])
        self.assertTrue(preflight["integrity_after"]["pty_engine24_unchanged"])
        self.assertTrue(preflight["pins_unchanged_before"]["ok"])
        self.assertTrue(preflight["pins_unchanged_after"]["ok"])
        self.assertTrue(preflight["no_forced_full_gc"])
        assert_sanitized((RESULTS / "preflight.json").read_text())

    def test_smoke_verified_before_full(self):
        summary = json.loads((RESULTS / "smoke" / "smoke_summary.json").read_text())
        self.assertTrue(summary["required_before_full"])
        self.assertTrue(summary["all_passed"])
        self.assertEqual(summary["plan_sha256"], sha256_file(PLAN))
        self.assertEqual(summary["arm"], "S1")
        self.assertEqual(summary["turns"], 70)
        self.assertEqual(summary["report_sha256"], sha256_file(RESULTS / "smoke" / "report.json"))
        self.assertEqual(summary["context_sha256"], sha256_file(RESULTS / "smoke" / "context.json"))
        self.assertTrue(summary["report_completed"])
        self.assertTrue(summary["completion_checks"]["ok"])
        self.assertTrue(summary["observer_checks"]["all_required_ok"])
        self.assertEqual(summary["context_request_count"], 71)
        self.assertEqual(summary["observer_request_summary"]["ok_count"], 71)
        self.assertEqual(summary["observer_request_summary"]["missing_codes"], [])
        self.assertIn(
            "markers_outside_direct_roles",
            summary["observer_request_summary"]["ambiguous_codes"],
        )
        self.assertEqual(summary["extra_provider_request_turns"][0]["turn"], 62)
        context = json.loads((RESULTS / "smoke" / "context.json").read_text())
        report = json.loads((RESULTS / "smoke" / "report.json").read_text())
        validate_context_sidecar(context, "S1", 70)
        self.assertEqual(len(context["requests"]), 71)
        timeline = report["provider_request_timeline"]
        self.assertEqual(len(timeline), 71)
        for req, tl in zip(context["requests"], timeline):
            self.assertEqual(req["index"], tl["request_index"] - 1)
            self.assertEqual(req["turn"], tl["last_turn"])
            self.assertEqual(req["request_bytes"], tl["request_bytes"])
        # Extra compaction call at turn 62 is distinguished by request index.
        extra = report["extra_provider_request_turns"][0]["requests"][0]
        extra_index = extra["request_index"] - 1
        self.assertEqual(context["requests"][extra_index]["turn"], 62)
        self.assertEqual(context["requests"][extra_index]["request_bytes"], extra["request_bytes"])
        self.assertEqual(context["requests"][extra_index + 1]["turn"], 62)
        assert_sanitized((RESULTS / "smoke" / "report.json").read_text())
        assert_sanitized((RESULTS / "smoke" / "context.json").read_text())


class FullArmsTests(unittest.TestCase):
    def test_four_arms_order_correctness_observer_and_same_snapshot(self):
        plan = json.loads(PLAN.read_text())
        plan_sha = sha256_file(PLAN)
        run_summary = json.loads((RESULTS / "run_summary.json").read_text())
        self.assertEqual(run_summary["order"], ARMS)
        self.assertTrue(run_summary["predeclared_all_four_included"])
        self.assertTrue(run_summary["no_rerolls"])
        self.assertTrue(run_summary["no_exclusions"])
        self.assertTrue(run_summary["preserve_incomplete_arms"])
        self.assertTrue(run_summary["smoke_verified_before_full"])
        self.assertTrue(run_summary["diagnostic_instrumented"])
        self.assertTrue(run_summary["diagnostic_disqualified_from_performance_comparisons"])
        self.assertTrue(run_summary["pins_preserved"])
        self.assertEqual(set(run_summary["arm_exit_statuses"]), set(ARMS))
        self.assertTrue(run_summary["all_arms_exit_zero"])
        previous_finish = None
        for arm in ARMS:
            report_path = RESULTS / arm / "report.json"
            context_path = RESULTS / arm / "context.json"
            self.assertTrue(report_path.is_file(), arm)
            self.assertTrue(context_path.is_file(), arm)
            report = json.loads(report_path.read_text())
            context = json.loads(context_path.read_text())
            self.assertEqual(report["arm"], arm)
            self.assertEqual(report["node_options"], ARM_OPTIONS[arm])
            self.assertEqual(report["j13_arm"], arm)
            self.assertEqual(report["j13_policy"], ARM_POLICY[arm])
            self.assertEqual(report["j13_plan_sha256"], plan_sha)
            self.assertEqual(report["j13_arm_order"], ARMS)
            self.assertTrue(report["diagnostic_instrumented"])
            self.assertTrue(report["diagnostic_disqualified_from_performance_comparisons"])
            self.assertEqual(report["turns_requested"], 650)
            self.assertEqual(report["turns_completed"], 650)
            self.assertEqual(report["lines_per_response"], 1000)
            self.assertEqual(report["max_prompt_tokens_env"], 1_000_000)
            self.assertEqual(report["max_output_tokens_env"], 32000)
            self.assertEqual(report["arm_limit_seconds"], 4500.0)
            self.assertTrue(report["completed"])
            self.assertFalse(report["timed_out"])
            self.assertIsNone(report["failure"])
            self.assertEqual(report["observed_output_markers"], 650)
            self.assertEqual(report["missing_markers"], [])
            self.assertEqual(len(report["rows"]), 650)
            self.assertEqual(len(report["checkpoints"]), 65)
            counts = report["counts_distinct"]
            self.assertEqual(counts["provider_request_count"], 651)
            self.assertEqual(counts["server_response_count"], 651)
            self.assertEqual(counts["extra_provider_request_count"], 1)
            self.assertEqual(counts["unaccounted_extra_provider_request_count"], 0)
            self.assertTrue(counts["request_count_ok"])
            self.assertTrue(counts["response_count_ok"])
            self.assertTrue(counts["output_marker_count_ok"])
            self.assertEqual(report["extra_provider_request_turns"][0]["turn"], 62)
            compaction = report["compaction"]
            self.assertTrue(compaction["observed"])
            self.assertEqual(compaction["compaction_start_count"], 1)
            self.assertEqual(compaction["compaction_complete_count"], 1)
            self.assertEqual(compaction["truncation_event_count"], 513)
            self.assertEqual(report["fixture"]["issue_count"], 0)
            self.assertEqual(report["close"]["method"], "/exit")
            self.assertTrue(report["close"]["clean"])
            self.assertEqual(report["close"]["exit_status"], 0)
            self.assertIsNone(report["close"]["signal"])
            self.assertTrue(report["workspace"]["disposable_cleaned"])
            self.assertTrue(report["workspace"]["workdir_unchanged"])
            self.assertFalse(report["workspace"]["trusted_folder_persisted"])
            self.assertEqual(report["tool_grants"], [])
            self.assertEqual(report["network"]["interfaces"], ["lo"])
            self.assertFalse(report["network"]["default_route_present"])
            self.assertEqual(report["network"]["external_connect"], "denied")
            self.assertTrue(report["no_forced_full_gc"])
            self.assertTrue(report["completion_checks"]["ok"], report["completion_checks"])
            self.assertTrue(report["integrity_after"]["package_unchanged"])
            self.assertTrue(report["integrity_after"]["pty_engine24_unchanged"])
            self.assertTrue(report["original_pins_preserved"])
            self.assertTrue(report["confirmation_memory_hook"]["all_ok"])
            self.assertTrue(report["app_child_flag_inheritance"]["child_inherited_options"])
            self.assertEqual(
                report["app_child_flag_inheritance"]["expected_node_options"],
                ARM_OPTIONS[arm],
            )
            self.assertTrue(report["observer_checks"]["all_required_ok"], report["observer_checks"])
            self.assertEqual(report["observer_sidecar_schema"], 1)
            self.assertEqual(report["observer_context_file"], "context.json")
            summary = report["observer_request_summary"]
            self.assertEqual(summary["request_count"], 651)
            self.assertEqual(summary["ok_count"], 651)
            self.assertEqual(summary["not_ok_count"], 0)
            self.assertEqual(summary["missing_codes"], [])
            self.assertEqual(summary["missing_request_count"], 0)
            self.assertIn("markers_outside_direct_roles", summary["ambiguous_codes"])
            self.assertGreater(summary["ambiguous_request_count"], 0)
            self.assertEqual(summary["content_type_counts"], {"text": summary["content_type_counts"]["text"]})
            validate_context_sidecar(context, arm, 650)
            self.assertEqual(len(context["requests"]), 651)
            timeline = report["provider_request_timeline"]
            self.assertEqual(len(timeline), 651)
            for req, tl in zip(context["requests"], timeline):
                self.assertEqual(req["index"], tl["request_index"] - 1)
                self.assertEqual(req["turn"], tl["last_turn"])
                self.assertEqual(req["request_bytes"], tl["request_bytes"])
                self.assertEqual(req["input_tokens"], max(1, tl["request_bytes"] // 4))
            extra = report["extra_provider_request_turns"][0]["requests"][0]
            extra_index = extra["request_index"] - 1
            self.assertEqual(context["requests"][extra_index]["turn"], 62)
            self.assertEqual(context["requests"][extra_index]["request_bytes"], extra["request_bytes"])
            self.assertEqual(context["requests"][extra_index + 1]["turn"], 62)
            # Sequential non-overlapping order A1 -> B1 -> B2 -> A2.
            started = report["started_at_utc"]
            finished = report["finished_at_utc"]
            if previous_finish is not None:
                self.assertLessEqual(previous_finish, started, arm)
            previous_finish = finished
            assert_sanitized(report_path.read_text())
            assert_sanitized(context_path.read_text())

    def test_strict_j12_audits_default_first_preserved(self):
        summary = json.loads((RESULTS / "audits" / "audit_summary.json").read_text())
        self.assertTrue(summary["no_gate_changes"])
        self.assertTrue(summary["pins_preserved"])
        self.assertEqual(
            summary["default_first_pair_orders"],
            {"pair1_default_first": ["A1", "B1"], "pair2_default_first": ["A2", "B2"]},
        )
        self.assertEqual(len(summary["pairs"]), 2)
        expected = [
            ("pair1_default_first", "A1", "B1", "pair1_A1_B1.json"),
            ("pair2_default_first", "A2", "B2", "pair2_A2_B2.json"),
        ]
        for pair_summary, (pair_id, base_arm, comp_arm, filename) in zip(
            summary["pairs"], expected
        ):
            self.assertEqual(pair_summary["pair_id"], pair_id)
            self.assertEqual(pair_summary["default_first_order"], [base_arm, comp_arm])
            self.assertEqual(pair_summary["base_arm"], base_arm)
            self.assertEqual(pair_summary["comparison_arm"], comp_arm)
            self.assertEqual(
                pair_summary["command_order"],
                [
                    f"results/audit_inputs/{base_arm}_report.json",
                    f"results/audit_inputs/{comp_arm}_report.json",
                ],
            )
            audit_path = RESULTS / "audits" / filename
            self.assertTrue(audit_path.is_file())
            audit = json.loads(audit_path.read_text())
            self.assertEqual(pair_summary["output_sha256"], sha256_file(audit_path))
            self.assertEqual(audit["schema"], "ozma.j12.timeline.v1")
            self.assertEqual(audit["tool"], "ozma-j12-timeline")
            self.assertFalse(audit["wins_claimed"])
            self.assertIsNone(audit["winner"])
            self.assertEqual(
                [r["label"] for r in audit["reports"]],
                [f"{base_arm}_report.json", f"{comp_arm}_report.json"],
            )
            for report in audit["reports"]:
                self.assertEqual(report["status"], "valid")
                self.assertTrue(report["complete"])
                self.assertTrue(report["valid"])
                self.assertTrue(report["checks_ok"])
                self.assertEqual(report["mismatches"], [])
                self.assertEqual(report["missing_checks"], [])
            # Re-run unchanged timeline binary on the same audit inputs.
            proc = subprocess.run(
                [
                    str(TIMELINE_BIN),
                    str(RESULTS / "audit_inputs" / f"{base_arm}_report.json"),
                    str(RESULTS / "audit_inputs" / f"{comp_arm}_report.json"),
                ],
                capture_output=True,
                text=True,
                timeout=180,
                cwd=str(HERE),
            )
            self.assertEqual(proc.returncode, pair_summary["exit_status"])
            self.assertEqual(json.loads(proc.stdout), audit)
            self.assertEqual(pair_summary["status"], audit["status"])
            self.assertEqual(pair_summary["complete"], audit["complete"])
            self.assertEqual(pair_summary["valid"], audit["valid"])
            self.assertEqual(pair_summary["wins_claimed"], False)
            self.assertIsNone(pair_summary["winner"])

    def test_all_outputs_sanitized_and_no_forced_gc(self):
        for path in sorted(RESULTS.rglob("*")):
            if path.is_file() and path.suffix in (".json", ".log"):
                assert_sanitized(path.read_text())
        readme = HERE / "README.md"
        if readme.exists():
            assert_sanitized(readme.read_text())
        for arm in ARMS:
            report = json.loads((RESULTS / arm / "report.json").read_text())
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
            text = (RESULTS / arm / "report.json").read_text()
            self.assertNotIn("global.gc(", text)
            self.assertNotIn("--expose-gc", text)


if __name__ == "__main__":
    unittest.main(verbosity=2)
