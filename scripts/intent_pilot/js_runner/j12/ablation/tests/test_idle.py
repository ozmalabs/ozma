#!/usr/bin/env python3
"""Tests for the J12 supplementary pre-exit idle-GC diagnostic."""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ABLATION = HERE.parent
sys.path.insert(0, str(ABLATION))
import idle_diagnostic as idle  # noqa: E402

RESULTS = ABLATION / "results"
SENSITIVE_PATTERNS = (r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME=")
RAW_CONTENT_MARKERS = ("const record_", "const long_", 'name:"sample"')


def read_json(path: Path):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


def write_json(path: Path, value: dict) -> None:
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(value) + "\n", encoding="utf-8")
    tmp.replace(path)


def wait_json(path: Path, predicate, timeout: float = 5.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = read_json(path)
        if value is not None and predicate(value):
            return value
        time.sleep(0.01)
    return None


class ProbeFixtureTests(unittest.TestCase):
    def run_fixture(self, tmp: Path, script_name: str, env_extra: dict):
        home = tmp / "home"
        home.mkdir()
        control = tmp / "control"
        control.mkdir(mode=0o700)
        script = tmp / script_name
        script.write_text(
            "let n = 0;\n"
            "setInterval(() => { n += 1; }, 50);\n"
            "setTimeout(() => { process.exit(0); }, 1100);\n",
            encoding="utf-8",
        )
        env = {
            "HOME": str(home),
            "TMPDIR": str(tmp),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "OZMA_J12_IDLE_PROBE": "1",
            "OZMA_J12_IDLE_DIR": str(control),
            **env_extra,
        }
        engine = idle.base.DEFAULT_ENGINE24.resolve(strict=True)
        proc = subprocess.Popen(
            [
                str(engine),
                "--expose-gc",
                "--require",
                str(idle.PROBE),
                str(script),
            ],
            cwd=str(tmp),
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        return proc, control

    def test_app_trigger_one_gc_and_control_requests(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-idle-app-", dir="/tmp/opencode"
        ) as tmp:
            tmp_path = Path(tmp)
            proc, control = self.run_fixture(
                tmp_path, "index.js", {"COPILOT_RUN_APP": "1"}
            )
            try:
                identity = wait_json(
                    control / "identity_app.json",
                    lambda item: item.get("schema") == 1,
                    timeout=5,
                )
                self.assertIsNotNone(identity)
                self.assertEqual(identity["role"], "app")
                self.assertTrue(identity["app_isolate"])
                self.assertTrue(identity["run_app_env"])
                self.assertEqual(identity["script_basename"], "index.js")
                self.assertEqual(identity["exec_basename"], "ozma-js")
                self.assertTrue(identity["expose_gc_available"])
                self.assertNotIn(str(control), json.dumps(identity))

                write_json(control / "request_app.json", {"request_id": 1})
                first = wait_json(
                    control / "response_app.json",
                    lambda item: item.get("request_id") == 1,
                )
                self.assertIsNotNone(first)
                self.assertEqual(first["gc_invoked_count"], 0)
                self.assertFalse(first["trigger_applied"])
                for key in idle.JS_NUMERIC_KEYS:
                    self.assertIsInstance(first[key], int)
                    self.assertGreaterEqual(first[key], 0)

                write_json(control / "trigger.json", {"action": "gc"})
                trigger = wait_json(
                    control / "trigger_result.json",
                    lambda item: item.get("schema") == 1,
                    timeout=5,
                )
                self.assertIsNotNone(trigger)
                self.assertTrue(trigger["applied"])
                self.assertEqual(trigger["gc_invoked_count"], 1)
                self.assertEqual(trigger["gc_method"], "global.gc")
                self.assertIsNone(trigger["gc_error"])
                self.assertEqual(trigger["role"], "app")

                write_json(control / "request_app.json", {"request_id": 2})
                second = wait_json(
                    control / "response_app.json",
                    lambda item: item.get("request_id") == 2,
                )
                self.assertIsNotNone(second)
                self.assertEqual(second["gc_invoked_count"], 1)
                self.assertTrue(second["trigger_applied"])

                # A second trigger must not invoke a second GC.
                write_json(control / "trigger.json", {"action": "gc"})
                time.sleep(0.12)
                write_json(control / "request_app.json", {"request_id": 3})
                third = wait_json(
                    control / "response_app.json",
                    lambda item: item.get("request_id") == 3,
                )
                self.assertIsNotNone(third)
                self.assertEqual(third["gc_invoked_count"], 1)

                out, err = proc.communicate(timeout=5)
                self.assertEqual(proc.returncode, 0, err[-1000:])
                final = read_json(control / "final_app.json")
                self.assertIsNotNone(final)
                self.assertEqual(final["gc_invoked_count"], 1)
                self.assertTrue(final["trigger_applied"])
                self.assertNotIn(str(control), json.dumps(final))
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=3)

            # No trigger: app must remain at gc count zero.
            with tempfile.TemporaryDirectory(
                prefix="j12-idle-ctrl-", dir="/tmp/opencode"
            ) as tmp2:
                control2 = Path(tmp2) / "control"
                proc2, control2 = self.run_fixture(
                    Path(tmp2), "index.js", {"COPILOT_RUN_APP": "1"}
                )
                try:
                    wait_json(
                        control2 / "identity_app.json",
                        lambda item: item.get("schema") == 1,
                        timeout=5,
                    )
                    write_json(control2 / "request_app.json", {"request_id": 1})
                    response = wait_json(
                        control2 / "response_app.json",
                        lambda item: item.get("request_id") == 1,
                    )
                    self.assertIsNotNone(response)
                    self.assertEqual(response["gc_invoked_count"], 0)
                    self.assertFalse(response["trigger_applied"])
                    out2, err2 = proc2.communicate(timeout=5)
                    self.assertEqual(proc2.returncode, 0, err2[-1000:])
                    final2 = read_json(control2 / "final_app.json")
                    self.assertEqual(final2["gc_invoked_count"], 0)
                    self.assertFalse(final2["trigger_applied"])
                    self.assertFalse((control2 / "trigger_result.json").exists())
                finally:
                    if proc2.poll() is None:
                        proc2.kill()
                        proc2.wait(timeout=3)

    def test_parent_role_never_applies_trigger(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-idle-parent-", dir="/tmp/opencode"
        ) as tmp:
            proc, control = self.run_fixture(
                Path(tmp), "npm-loader.js", {}
            )
            try:
                identity = wait_json(
                    control / "identity_parent.json",
                    lambda item: item.get("schema") == 1,
                    timeout=5,
                )
                self.assertIsNotNone(identity)
                self.assertEqual(identity["role"], "parent")
                self.assertFalse(identity["app_isolate"])
                self.assertFalse(identity["run_app_env"])
                self.assertEqual(identity["script_basename"], "npm-loader.js")
                write_json(control / "trigger.json", {"action": "gc"})
                time.sleep(0.15)
                write_json(control / "request_parent.json", {"request_id": 1})
                response = wait_json(
                    control / "response_parent.json",
                    lambda item: item.get("request_id") == 1,
                )
                self.assertIsNotNone(response)
                self.assertEqual(response["gc_invoked_count"], 0)
                self.assertFalse(response["trigger_applied"])
                self.assertFalse((control / "trigger_result.json").exists())
                out, err = proc.communicate(timeout=5)
                self.assertEqual(proc.returncode, 0, err[-1000:])
                final = read_json(control / "final_parent.json")
                self.assertEqual(final["gc_invoked_count"], 0)
                self.assertFalse(final["trigger_applied"])
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=3)

    def test_probe_inert_without_opt_in(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-idle-off-", dir="/tmp/opencode"
        ) as tmp:
            tmp_path = Path(tmp)
            home = tmp_path / "home"
            home.mkdir()
            control = tmp_path / "control"
            control.mkdir()
            script = tmp_path / "index.js"
            script.write_text("setTimeout(() => process.exit(0), 100);\n")
            env = {
                "HOME": str(home),
                "TMPDIR": str(tmp),
                "PATH": "/usr/bin:/bin",
                "LANG": "C.UTF-8",
                "COPILOT_RUN_APP": "1",
                "OZMA_J12_IDLE_DIR": str(control),
            }
            engine = idle.base.DEFAULT_ENGINE24.resolve(strict=True)
            proc = subprocess.run(
                [
                    str(engine),
                    "--expose-gc",
                    "--require",
                    str(idle.PROBE),
                    str(script),
                ],
                cwd=str(tmp),
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=20,
                text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-1000:])
            self.assertEqual(list(control.iterdir()), [])


class SmokeIntegrationTests(unittest.TestCase):
    def test_small_idle_pair(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-idle-test-", dir="/tmp/opencode"
        ) as tmp:
            proc = subprocess.run(
                [
                    sys.executable,
                    str(ABLATION / "idle_diagnostic.py"),
                    "--smoke",
                    "--turns",
                    "1",
                    "--lines",
                    "3",
                    "--settle",
                    "0",
                    "--before-trigger",
                    "0.15",
                    "--post-1s",
                    "0.05",
                    "--post-5s",
                    "0.1",
                    "--post-10s",
                    "0.15",
                    "--arm-limit",
                    "60",
                    "--results-dir",
                    tmp,
                ],
                capture_output=True,
                text=True,
                timeout=180,
                env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"},
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
            summary = read_json(Path(tmp) / "idle_smoke_summary.json")
            self.assertTrue(summary["all_checks_ok"], summary["checks"])
            self.assertTrue(summary["forbidden_pattern_scan"]["clean"])
            self.assertEqual(len(summary["trial_summaries"]), 2)
            by_arm = {trial["arm"]: trial for trial in summary["trial_summaries"]}
            self.assertEqual(set(by_arm), {"gc_intervention", "control_wait"})
            for arm, trial in by_arm.items():
                self.assertTrue(trial["completed"], trial.get("failure"))
                self.assertEqual(trial["turns_completed"], 2)
                self.assertEqual(trial["observed_output_markers"], 2)
                self.assertEqual(trial["provider_request_count"], 2)
                self.assertEqual(trial["server_response_count"], 2)
                self.assertTrue(trial["close"]["clean"])
                self.assertEqual(trial["close"]["method"], "/exit")
                self.assertEqual(
                    [sample["label"] for sample in trial["samples"]],
                    idle.SAMPLE_LABELS,
                )
                for sample in trial["samples"]:
                    for side in ("app", "parent"):
                        for key in (
                            "pss_anon_kib",
                            "pss_file_kib",
                            "pss_kib",
                            "rss_kib",
                        ):
                            self.assertIn(key, sample[side]["process"])
                        for key in idle.JS_NUMERIC_KEYS:
                            self.assertIn(key, sample[side]["js"])
                if arm == "gc_intervention":
                    self.assertTrue(trial["trigger"]["trigger_file_written"])
                    self.assertEqual(trial["trigger"]["gc_invoked_count"], 1)
                    self.assertTrue(trial["trigger"]["trigger_result"]["applied"])
                    self.assertEqual(
                        trial["app_gc_invoked_counts_by_label"]["after_2s"], 0
                    )
                    self.assertEqual(
                        trial["app_gc_invoked_counts_by_label"]["after_trigger"], 1
                    )
                    self.assertEqual(
                        trial["app_gc_invoked_counts_by_label"]["after_26"], 1
                    )
                    self.assertIsNotNone(trial["timings"]["trigger_wall_s"])
                    self.assertIsNotNone(trial["timings"]["gc_call_ms"])
                else:
                    self.assertFalse(trial["trigger"]["trigger_file_written"])
                    self.assertIsNone(trial["timings"]["trigger_wall_s"])
                    self.assertTrue(
                        all(
                            count == 0
                            for count in trial[
                                "app_gc_invoked_counts_by_label"
                            ].values()
                        )
                    )
                self.assertEqual(trial["final_status"]["app"]["gc_invoked_count"], 1 if arm == "gc_intervention" else 0)
                self.assertEqual(
                    trial["final_status"]["parent"]["gc_invoked_count"], 0
                )
                self.assertTrue(trial["workspace"]["disposable_cleaned"])
            serialized = json.dumps(summary, sort_keys=True)
            for pattern in SENSITIVE_PATTERNS:
                self.assertIsNone(re.search(pattern, serialized))
            for marker in RAW_CONTENT_MARKERS:
                self.assertNotIn(marker, serialized)


class StoredResultsTests(unittest.TestCase):
    def assert_sanitized(self, path: Path) -> None:
        self.assertLess(path.stat().st_size, 1024 * 1024, path.name)
        text = path.read_text(encoding="utf-8")
        for pattern in SENSITIVE_PATTERNS:
            self.assertIsNone(re.search(pattern, text), f"{path.name}: {pattern}")
        for marker in RAW_CONTENT_MARKERS:
            self.assertNotIn(marker, text, path.name)

    def test_stored_idle_smoke_if_present(self):
        path = RESULTS / "idle_smoke_summary.json"
        if not path.exists():
            self.skipTest("stored idle smoke summary not generated")
        self.assert_sanitized(path)
        summary = read_json(path)
        self.assertTrue(summary["all_checks_ok"], summary["checks"])
        self.assertEqual(summary["mode"], "smoke")
        self.assertEqual(len(summary["trial_summaries"]), 2)
        for trial_path in sorted(
            (RESULTS / "idle_smoke_trials").glob("*.json")
        ):
            self.assert_sanitized(trial_path)

    def test_stored_idle_full_if_present(self):
        path = RESULTS / "idle_summary.json"
        if not path.exists():
            self.skipTest("stored idle full summary not generated")
        self.assert_sanitized(path)
        summary = read_json(path)
        self.assertTrue(summary["all_checks_ok"], summary["checks"])
        self.assertEqual(summary["mode"], "full")
        self.assertEqual(summary["design"]["arms"], ["gc_intervention", "control_wait"])
        self.assertEqual(summary["design"]["turns_before_idle"], 25)
        self.assertEqual(summary["design"]["extra_turn"], 26)
        self.assertEqual(summary["design"]["lines_per_response"], 1000)
        self.assertEqual(
            summary["design"]["schedule_s"],
            {
                "before_trigger": 2.0,
                "post_trigger_1": 1.0,
                "post_trigger_5": 5.0,
                "post_trigger_10": 10.0,
            },
        )
        self.assertEqual(len(summary["trial_summaries"]), 4)
        self.assertFalse(summary["claim_of_benefit"])
        self.assertTrue(summary["package_unchanged"])
        for trial in summary["trial_summaries"]:
            self.assertTrue(trial["completed"], trial.get("failure"))
            self.assertEqual(trial["turns_requested"], 25)
            self.assertEqual(trial["turns_completed"], 26)
            self.assertEqual(trial["observed_output_markers"], 26)
            self.assertEqual(trial["provider_request_count"], 26)
            self.assertEqual(trial["server_response_count"], 26)
            self.assertTrue(trial["close"]["clean"])
            self.assertEqual(trial["close"]["method"], "/exit")
            self.assertEqual(
                [sample["label"] for sample in trial["samples"]],
                idle.SAMPLE_LABELS,
            )
            self.assertEqual(trial["timings"]["gc_call_ms"] is not None, trial["arm"] == "gc_intervention")
            if trial["arm"] == "gc_intervention":
                self.assertTrue(trial["trigger"]["trigger_file_written"])
                self.assertEqual(trial["trigger"]["gc_invoked_count"], 1)
                self.assertEqual(trial["final_status"]["app"]["gc_invoked_count"], 1)
            else:
                self.assertFalse(trial["trigger"]["trigger_file_written"])
                self.assertEqual(
                    trial["app_gc_invoked_counts_by_label"]["after_26"], 0
                )
                self.assertEqual(trial["final_status"]["app"]["gc_invoked_count"], 0)
            self.assertEqual(trial["final_status"]["parent"]["gc_invoked_count"], 0)
            self.assertTrue(trial["workspace"]["disposable_cleaned"])
            self.assertNotIn(
                "trigger_result",
                trial["trigger"] if trial["arm"] == "control_wait" else {},
            )
        for trial_path in sorted((RESULTS / "idle_trials").glob("*.json")):
            self.assert_sanitized(trial_path)
            report = read_json(trial_path)
            self.assertTrue(report["completed"], report.get("failure"))
            self.assertEqual(len(report["rows"]), 26)
            self.assertEqual(len(report["samples"]), 7)


if __name__ == "__main__":
    unittest.main(verbosity=2)
